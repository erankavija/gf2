//! The one place where forward sparse products use the Rayon pool.
//!
//! A product prepares on the caller: it resolves policies, admits tables and
//! reads tuning. CSR logarithms share the accepted product strips.
//! It then encodes the right operand, split over its cells, and
//! computes its rows, split over the stored entries. Workers borrow what the
//! caller prepared.

use crate::field::FiniteField;
use crate::reference::{RowStrips, TowerPresentation};
use std::ops::Range;

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static SPARSE_ROW_STRIPS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Row strips of the last forward sparse product that this thread called. One
/// strip is the serial route.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[must_use]
pub fn last_row_strips() -> Option<usize> {
    SPARSE_ROW_STRIPS.get()
}

/// Consecutive ranges of rows or cells.
#[cfg(feature = "parallel")]
#[derive(Debug)]
struct Strips {
    /// Start of each range, then the end of the last.
    bounds: Vec<usize>,
    total: usize,
    /// The largest share of `total` in one range.
    heaviest: usize,
}

#[cfg(feature = "parallel")]
impl Strips {
    /// At most `count` ranges of rows, of which the heaviest holds as few
    /// entries as any such partition allows. Equal shares come first, where a
    /// row weighs its entries and one more: that spreads runs of empty rows.
    fn of_rows(row_ptr: &[usize], count: usize) -> Self {
        let rows = row_ptr.len() - 1;
        let weight = |row: usize| row_ptr[row] - row_ptr[0] + row;
        let cut_weight = weight(rows);
        let mut bounds = Vec::with_capacity(count + 1);
        bounds.push(0);
        for i in 1..count {
            // The first row at which the weight reaches i/count of the total.
            let target = (cut_weight as u128 * i as u128).div_ceil(count as u128) as usize;
            let (mut low, mut high) = (bounds[bounds.len() - 1], rows);
            while low < high {
                let middle = low + (high - low) / 2;
                if weight(middle) < target {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            if low > bounds[bounds.len() - 1] && low < rows {
                bounds.push(low);
            }
        }
        bounds.push(rows);
        // Empty rows affect the cuts but incur no entry products.
        let mut heaviest = bounds
            .windows(2)
            .map(|b| row_ptr[b[1]] - row_ptr[b[0]])
            .max()
            .unwrap_or(0);
        let total = row_ptr[rows] - row_ptr[0];
        // Bisect the least load that `count` ranges can hold.
        let mut least = total.div_ceil(count);
        let mut probe = Vec::new();
        while least < heaviest {
            let load = least + (heaviest - least) / 2;
            if Self::fill(row_ptr, count, load, &mut probe) {
                std::mem::swap(&mut bounds, &mut probe);
                heaviest = load;
            } else {
                least = load + 1;
            }
        }
        Self {
            bounds,
            total,
            heaviest,
        }
    }

    /// Sets `bounds` to ranges that each take rows while they hold at most
    /// `load` entries. Whether `count` of them reach the last row.
    fn fill(row_ptr: &[usize], count: usize, load: usize, bounds: &mut Vec<usize>) -> bool {
        let rows = row_ptr.len() - 1;
        bounds.clear();
        bounds.reserve_exact(count + 1);
        bounds.push(0);
        let mut start = 0;
        while start < rows {
            let fitting = row_ptr[start + 1..].partition_point(|&e| e - row_ptr[start] <= load);
            if fitting == 0 || bounds.len() > count {
                return false;
            }
            start += fitting;
            bounds.push(start);
        }
        true
    }

    /// At most `count` ranges that differ by at most one cell.
    fn of_cells(cells: usize, count: usize) -> Self {
        let count = count.min(cells).max(1);
        let offset = |i| crate::compute::partition_offset(cells, count, i);
        Self {
            bounds: (0..=count).map(offset).collect(),
            total: cells,
            heaviest: cells.div_ceil(count),
        }
    }

    /// Runs `kernel` once per range on its `width` outputs per item. Whether
    /// every call returned `true`.
    // Keep one Rayon scheduler per output type. Dispatch through the borrowed
    // kernel costs one indirect call per strip, outside the row loops.
    #[inline(never)]
    fn run<T: Send>(
        &self,
        width: usize,
        mut out: &mut [T],
        kernel: &(dyn Fn(Range<usize>, &mut [T]) -> bool + Sync),
    ) -> bool {
        use rayon::prelude::*;
        let mut tasks = Vec::with_capacity(self.bounds.len() - 1);
        for bounds in self.bounds.windows(2) {
            let (strip, rest) = out.split_at_mut((bounds[1] - bounds[0]) * width);
            tasks.push((bounds[0]..bounds[1], strip));
            out = rest;
        }
        crate::field::matrix::map_pool_tasks(
            tasks.into_par_iter().with_max_len(1),
            |(items, out)| kernel(items, out),
        )
        .into_iter()
        .all(|valid| valid)
    }
}

/// What the choice of strips depends on beside the product.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy)]
struct Pool {
    workers: usize,
    caller: crate::compute::Caller,
    caches: crate::compute::HostCaches,
}

#[cfg(feature = "parallel")]
impl Pool {
    fn with_workers(workers: usize) -> Self {
        Self {
            workers,
            caller: crate::compute::Caller::current(),
            caches: crate::tuning::host_caches(),
        }
    }

    fn pays(self, total: usize, heaviest: usize, units: usize) -> bool {
        self.caller
            .uniform_split_pays(total, heaviest, units, self.workers, self.caches, 0)
    }

    /// At most W strips imply H ≥ total/W, so even equal strips require
    /// work > h · L1d · W²/(W−1) ≥ 4h · L1d. Use the full work without
    /// rounding an odd count into halves. Overflow leaves the decision to
    /// the selected kernel, which compares the actual shares.
    #[cfg(not(verify_lean))]
    fn could_split(self, total: usize, units: usize) -> bool {
        // A saturated bound cannot rule out a split, even for one item.
        if total != 0 && units == usize::MAX {
            return true;
        }
        let Some(work) = total.checked_mul(units) else {
            return true;
        };
        self.caller.split_pays(
            work as u128 * self.caches.line as u128,
            2,
            1,
            2,
            self.caches.l1d as u128,
        )
    }

    /// Rows charge at most one product per entry and lane. Separate passes
    /// convert the entries, the RHS or the result, each at most three units
    /// per cell. Use the maximum because each pass decides independently.
    #[cfg(not(verify_lean))]
    fn could_pay<F: FiniteField>(
        self,
        matrix: &super::SpFieldMatrix<F>,
        tower: TowerPresentation,
        width: usize,
    ) -> bool {
        let per_product = matrix
            .values
            .first()
            .map_or(0, |v| v.product_units::<true>(tower));
        let items = matrix.nnz().max(matrix.rows).max(matrix.cols);
        let units = per_product.max(super::convolution::PRODUCTS);
        width
            .checked_mul(units)
            .is_none_or(|u| self.could_split(items, u))
    }
}

#[cfg(not(verify_lean))]
impl TowerPresentation {
    /// A tower may instead use a prime quotient of its absolute degree.
    pub(crate) fn product_bound(self, value: &impl FiniteField, native: usize) -> usize {
        match self {
            Self::Native => native,
            Self::Automatic | Self::Flat => native.max(value.extension_degree().saturating_pow(2)),
        }
    }
}

impl RowStrips {
    /// Keep a one-worker product in the serial specialization. Querying the
    /// global pool starts its threads, even when it has just one worker.
    #[inline(always)]
    pub(super) fn uses_pool<F: FiniteField>(
        self,
        matrix: &super::SpFieldMatrix<F>,
        tower: TowerPresentation,
        width: usize,
    ) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        SPARSE_ROW_STRIPS.set(Some(1));
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        {
            if self == Self::Serial
                || width == 0
                || (matrix.rows <= 1 && matrix.cols.saturating_mul(width) <= 1)
            {
                return false;
            }
            if self == Self::Automatic {
                // A pool worker pays the smaller hand-over. Reject before
                // reading thread-local state or discovering the global pool.
                let least = Pool {
                    caller: crate::compute::Caller::PoolWorker,
                    workers: 2,
                    caches: crate::tuning::host_caches(),
                };
                if !least.could_pay(matrix, tower, width) {
                    return false;
                }
            }
            rayon::current_num_threads() > 1
        }
        #[cfg(any(not(feature = "parallel"), verify_lean))]
        {
            let _ = (matrix, tower, width);
            false
        }
    }

    /// The strips to hand to the pool, or `None` for the calling thread.
    ///
    /// Each word product or lookup costs one cache line of L1d reads.
    #[cfg(feature = "parallel")]
    fn select(
        self,
        pool: Pool,
        total: usize,
        units: usize,
        strips: impl Fn(usize) -> Strips,
    ) -> Option<Strips> {
        let workers = pool.workers;
        if self == Self::Serial || workers < 2 {
            return None;
        }
        let pays = |heaviest| self == Self::Rayon || pool.pays(total, heaviest, units);
        // No partition beats equal strips, so a small product builds none.
        if !pays(total.div_ceil(workers)) {
            return None;
        }
        let strips = strips(workers);
        debug_assert_eq!(total, strips.total);
        (strips.bounds.len() > 2 && pays(strips.heaviest)).then_some(strips)
    }

    /// The split of a product with the CSR rows `row_ptr`, at `units` of work per
    /// stored entry. `None` leaves every row to the caller, whose own loop
    /// then shares no variable with the code that hands out strips.
    #[inline(always)]
    pub(crate) fn plan_rows(self, row_ptr: &[usize], units: usize) -> Option<Plan> {
        #[cfg(any(test, feature = "test-support"))]
        SPARSE_ROW_STRIPS.set(Some(1));
        #[cfg(feature = "parallel")]
        {
            let entries = row_ptr[row_ptr.len() - 1] - row_ptr[0];
            if self != Self::Serial {
                return self.plan(entries, units, |n| Strips::of_rows(row_ptr, n));
            }
        }
        #[cfg(not(feature = "parallel"))]
        let _ = (row_ptr, units);
        None
    }

    /// The split of `cells` independent outputs of `units` work each.
    #[inline(always)]
    pub(super) fn plan_cells(self, cells: usize, units: usize) -> Option<Plan> {
        #[cfg(feature = "parallel")]
        if self != Self::Serial {
            return self.plan(cells, units, |n| Strips::of_cells(cells, n));
        }
        #[cfg(not(feature = "parallel"))]
        let _ = (cells, units);
        None
    }

    #[cfg(feature = "parallel")]
    #[inline(never)]
    fn plan(self, total: usize, units: usize, strips: impl Fn(usize) -> Strips) -> Option<Plan> {
        let pool = Pool::with_workers(rayon::current_num_threads());
        let strips = self.select(pool, total, units, strips)?;
        Some(Plan {
            route: self,
            pool,
            strips,
        })
    }

    /// Encodes `values` into a new vector of as many cells, at `units` each,
    /// with one `scratch` per thread. `None` when any call of `encode` declines.
    #[inline(always)]
    pub(crate) fn encode<S: Sync, W, T: Copy + Send + Sync>(
        self,
        values: &[S],
        units: usize,
        blank: T,
        scratch: impl Fn() -> W + Sync,
        encode: impl Fn(&mut W, &S) -> Option<T> + Sync,
    ) -> Option<Vec<T>> {
        Plan::encode(
            self.plan_cells(values.len(), units),
            values,
            blank,
            scratch,
            encode,
        )
    }

    /// Maps `values` to a compile-time field by `convert`, which keeps length and
    /// order.
    #[cfg(not(verify_lean))]
    pub(crate) fn convert<S: Sync, T: FiniteField>(
        self,
        values: &[S],
        convert: impl Fn(&[S]) -> Vec<T> + Sync,
    ) -> Vec<T> {
        self.convert_strips(values, &convert)
            .unwrap_or_else(|| convert(values))
    }

    /// [`Self::convert`] on the pool, or `None` where it stays serial, so that a
    /// caller that owns the values can hand them over.
    #[cfg(not(verify_lean))]
    pub(super) fn convert_strips<S: Sync, T: FiniteField>(
        self,
        values: &[S],
        convert: impl Fn(&[S]) -> Vec<T> + Sync,
    ) -> Option<Vec<T>> {
        // A few moves per coordinate, as for the two halves of a packed entry.
        let plan = self.plan_cells(values.len(), super::convolution::PRODUCTS)?;
        let zero = T::zero_hint().expect("flat presentations are compile-time fields");
        plan.cells(zero, |cells, out| {
            for (cell, value) in out.iter_mut().zip(convert(&values[cells])) {
                *cell = value;
            }
            true
        })
    }

    /// Compute into the initialized output with the original CSR entry indices.
    #[inline(always)]
    pub(crate) fn fill_rows<T: Send>(
        self,
        row_ptr: &[usize],
        width: usize,
        units: usize,
        out: &mut [T],
        kernel: impl Fn(&[usize], &mut [T]) + Sync,
    ) {
        if let Some(plan) = self.plan_rows(row_ptr, units) {
            plan.fill(width, out, |rows, cells| {
                kernel(&row_ptr[rows.start..=rows.end], cells);
                true
            });
        } else {
            kernel(row_ptr, out);
        }
    }
}

/// A product that the pool computes, one strip per task.
#[cfg(feature = "parallel")]
pub(crate) struct Plan {
    route: RowStrips,
    pool: Pool,
    strips: Strips,
}

/// Without a pool no product has one.
#[cfg(not(feature = "parallel"))]
pub(crate) enum Plan {}

impl Plan {
    /// Projects the product's row cuts onto its CSR entries. Empty strips
    /// retain their place and write an empty slice.
    #[cfg(not(verify_lean))]
    pub(super) fn entries(&self, row_ptr: &[usize]) -> Self {
        #[cfg(feature = "parallel")]
        {
            #[cfg(test)]
            super::log_products::LOG_PACK_STRIPS.set(Some(self.strips.bounds.len() - 1));
            let bounds = self
                .strips
                .bounds
                .iter()
                .map(|&r| row_ptr[r] - row_ptr[0])
                .collect();
            Self {
                route: self.route,
                pool: self.pool,
                strips: Strips {
                    bounds,
                    total: self.strips.total,
                    heaviest: self.strips.heaviest,
                },
            }
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = row_ptr;
            match *self {}
        }
    }

    /// The number of strips, which a test build records for a packing.
    #[cfg(all(test, not(verify_lean)))]
    pub(super) fn strip_count(&self) -> usize {
        #[cfg(feature = "parallel")]
        {
            self.strips.bounds.len() - 1
        }
        #[cfg(not(feature = "parallel"))]
        match *self {}
    }

    #[inline(always)]
    pub(super) fn encode<S: Sync, W, T: Copy + Send + Sync>(
        plan: Option<Self>,
        values: &[S],
        blank: T,
        scratch: impl Fn() -> W + Sync,
        encode: impl Fn(&mut W, &S) -> Option<T> + Sync,
    ) -> Option<Vec<T>> {
        // One pass without an early exit.
        if let Some(plan) = plan {
            return plan.cells(blank, |cells, out| {
                let (mut scratch, mut valid) = (scratch(), true);
                for (cell, value) in out.iter_mut().zip(&values[cells]) {
                    match encode(&mut scratch, value) {
                        Some(code) => *cell = code,
                        None => valid = false,
                    }
                }
                valid
            });
        }
        let (mut scratch, mut valid) = (scratch(), true);
        let cells = values.iter().map(|value| {
            encode(&mut scratch, value).unwrap_or_else(|| {
                valid = false;
                blank
            })
        });
        // The exact length fills the allocation without capacity checks.
        let cells = cells.collect();
        valid.then_some(cells)
    }

    #[cfg(not(verify_lean))]
    pub(super) fn shares_convolution(
        &self,
        rhs: &[super::convolution::Halves],
        width: usize,
    ) -> bool {
        self.shares_packed_rhs::<super::convolution::Halves>(
            rhs.len(),
            width,
            super::convolution::PRODUCTS,
            true,
        )
    }

    #[cfg(not(verify_lean))]
    pub(super) fn shares_logs(&self, rhs_len: usize, width: usize) -> bool {
        self.shares_packed_rhs::<u32>(rhs_len, width, 1, false)
    }

    /// A caller that packs alone shares newly written lines with the strips.
    /// The private footprint and the strip traffic overlap, so use the larger.
    #[cfg(not(verify_lean))]
    fn shares_packed_rhs<T>(
        &self,
        rhs_len: usize,
        width: usize,
        products: usize,
        convolution: bool,
    ) -> bool {
        let bytes = rhs_len as u128 * size_of::<T>() as u128;
        #[cfg(feature = "parallel")]
        {
            let pool = self.pool;
            if self.route == RowStrips::Rayon
                || pool.pays(rhs_len, rhs_len.div_ceil(pool.workers), products)
            {
                return true;
            }
            // Only a positive line size admits a plan.
            let line = pool.caches.line as u128;
            let l1 = pool.caches.l1d as u128;
            let operand = bytes.div_ceil(line) * line;
            let private = if convolution { 2 * l1.min(bytes) } else { 0 };
            let row = size_of::<T>() as u128 * width as u128;
            let touches = (self.strips.heaviest as u128)
                .saturating_mul(row.div_ceil(line))
                .saturating_mul(line);
            let distinct = touches.min(operand);
            // Reclaim each distinct line once. If the operand exceeds L1d,
            // irregular indexing may fetch it again on every access.
            let reads = if operand <= l1 { distinct } else { touches };
            pool.caller.uniform_split_pays(
                self.strips.total,
                self.strips.heaviest,
                products.saturating_mul(width),
                pool.workers,
                pool.caches,
                private.max(distinct.saturating_add(reads)),
            )
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (bytes, width, products, convolution);
            match *self {}
        }
    }

    /// Writes disjoint strips into an already initialized destination.
    #[inline(never)]
    pub(crate) fn fill<T: Send>(
        self,
        width: usize,
        out: &mut [T],
        kernel: impl Fn(Range<usize>, &mut [T]) -> bool + Sync,
    ) -> bool {
        #[cfg(feature = "parallel")]
        {
            let valid = self.strips.run(width, out, &kernel);
            #[cfg(any(test, feature = "test-support"))]
            SPARSE_ROW_STRIPS.set(Some(self.strips.bounds.len() - 1));
            valid
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (width, out, kernel);
            match self {}
        }
    }

    /// Every row, from a `kernel` that writes a range of them into cells that
    /// hold `zero`.
    #[inline(never)]
    pub(crate) fn rows<F: FiniteField>(
        self,
        width: usize,
        zero: &F,
        kernel: impl Fn(Range<usize>, &mut [F]) + Sync,
    ) -> Vec<F> {
        #[cfg(feature = "parallel")]
        {
            let rows = self.strips.bounds[self.strips.bounds.len() - 1];
            let mut out = self.route.zeros(self.pool, rows * width, zero);
            self.fill(width, &mut out, |rows, cells| {
                kernel(rows, cells);
                true
            });
            out
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (width, zero, kernel);
            match self {}
        }
    }

    /// One output per cell, from a `kernel` that reports whether its range is
    /// valid. `None` when any range is not.
    #[inline(never)]
    pub(super) fn cells<T: Clone + Send + Sync>(
        self,
        blank: T,
        kernel: impl Fn(Range<usize>, &mut [T]) -> bool + Sync,
    ) -> Option<Vec<T>> {
        #[cfg(feature = "parallel")]
        {
            let strips = self.strips;
            let mut out = vec![blank; strips.bounds[strips.bounds.len() - 1]];
            strips.run(1, &mut out, &kernel).then_some(out)
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (blank, kernel);
            match self {}
        }
    }
}

#[cfg(feature = "parallel")]
impl RowStrips {
    /// Zeros for a split product. Those of a runtime field share the reference
    /// count of one handle, for which workers would contend.
    fn zeros<F: FiniteField>(self, pool: Pool, cells: usize, zero: &F) -> Vec<F> {
        use rayon::prelude::*;
        let bytes = cells as u128 * size_of::<F>() as u128;
        let line = pool.caches.line as u128;
        // The entire fill is charged in whole lines, shared by its cells.
        let fill = F::zero_hint().is_some()
            && cells > 1
            && (self == Self::Rayon
                || pool.caller.split_pays(
                    bytes.div_ceil(line) * line,
                    cells as u128,
                    cells.div_ceil(pool.workers) as u128,
                    pool.workers,
                    pool.caches.l1d as u128,
                ));
        if fill {
            crate::field::matrix::exclude_pool_waits(|| {
                rayon::iter::repeat_n(zero.clone(), cells).collect()
            })
        } else {
            vec![zero.clone(); cells]
        }
    }
}

#[cfg(all(test, feature = "parallel", not(verify_lean)))]
mod tests {
    use super::*;
    use crate::compute::{Caller, HostCaches};
    use crate::field::matrix::FieldMatrix;
    use crate::field::resources::ResourcePolicy;
    use crate::field::sparse_matrix::{add_whole_product, csr_matvec_into, SpFieldMatrix};
    use crate::field::{ConstField, FieldPoly, FieldVec, RowsOutcome};
    use crate::gf2m::{Gf2mElement, Gf2mElement_, Gf2mField, Gf2mField_, Gf2mWide, Gf2mWideConfig};
    use crate::gfp::Fp;
    use crate::gfpn::{ConstQuotient, ConstQuotientConfig, QuotientField};
    use crate::reference::Routes;
    use rayon::ThreadPoolBuilder;

    const CALLERS: [Caller; 2] = [Caller::PoolWorker, Caller::OutsidePool];

    fn pool(workers: usize, caller: Caller) -> Pool {
        let caches = HostCaches {
            l1d: 32 << 10,
            l2: 512 << 10,
            line: 64,
        };
        Pool {
            workers,
            caller,
            caches,
        }
    }

    #[test]
    fn caller_packed_convolution_pays_for_sharing_and_reuse() {
        for caller in CALLERS {
            for (n, weight, width) in [(1805, 8, 1), (228, 4, 16)] {
                let ptr = pointers(std::iter::repeat_n(weight, n));
                let packed = vec![[0u64; 2]; n * width];
                let units = super::super::convolution::PRODUCTS * width;
                for workers in [4, 6, 12, 24] {
                    let pool = pool(workers, caller);
                    for route in [RowStrips::Automatic, RowStrips::Rayon] {
                        let plan = route
                            .select(pool, n * weight, units, |w| Strips::of_rows(&ptr, w))
                            .map(|strips| Plan {
                                route,
                                pool,
                                strips,
                            });
                        assert_eq!(
                            plan.is_some_and(|p| p.shares_convolution(&packed, width)),
                            route == RowStrips::Rayon || workers != 24,
                            "{caller:?} {n} {workers} {route:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn caller_packed_logs_cross_line_cache_and_encoding_boundaries() {
        let pool = pool(24, Caller::OutsidePool);
        for (n, expected) in [
            (7902, false),
            (7903, true),
            (7904, true),
            (7905, false),
            (7908, false),
            (7909, true),
            (8192, true),
            (8193, false),
            (38467, false),
            (38468, true),
        ] {
            let ptr = pointers(std::iter::repeat_n(8, n));
            let strips = Strips::of_rows(&ptr, pool.workers);
            let plan = Plan {
                route: RowStrips::Automatic,
                pool,
                strips,
            };
            assert_eq!(plan.shares_logs(n, 1), expected, "{n}");
        }
    }

    /// Row pointers of rows with the given entry counts.
    fn pointers(weights: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let ends = weights.into_iter().scan(0, |end, weight| {
            *end += weight;
            Some(*end)
        });
        std::iter::once(0).chain(ends).collect()
    }

    #[test]
    fn strips_cover_the_rows_once_and_report_the_heaviest() {
        let shapes: [Vec<usize>; 7] = [
            vec![],
            vec![0],
            vec![0; 65],
            vec![6; 64],
            (0..63)
                .map(|r| if r / 9 % 2 == 0 { 0 } else { 12 })
                .collect(),
            (0..64).map(|r| if r == 40 { 900 } else { 1 }).collect(),
            (0..200).collect(),
        ];
        for weights in shapes {
            let row_ptr = pointers(weights.iter().copied());
            for count in [1, 2, 3, 6, 12, 300] {
                let strips = Strips::of_rows(&row_ptr, count);
                let bounds = &strips.bounds;
                assert_eq!((bounds[0], bounds[bounds.len() - 1]), (0, weights.len()));
                assert!(bounds.len() <= count + 1);
                if !weights.is_empty() {
                    assert!(bounds.windows(2).all(|b| b[0] < b[1]), "{bounds:?}");
                }
                let of = |rows: Range<usize>| weights[rows].iter().sum::<usize>();
                let shares = bounds.windows(2).map(|b| of(b[0]..b[1]));
                assert_eq!(strips.heaviest, shares.max().unwrap());
                assert_eq!(strips.total, of(0..weights.len()));
                // A cut misses its place by less than one row.
                let row = weights.iter().max().map_or(0, |w| w + 1);
                let weight = strips.total + weights.len();
                assert!(bounds
                    .windows(2)
                    .all(|b| { of(b[0]..b[1]) + (b[1] - b[0]) <= weight.div_ceil(count) + row }));
                assert!(strips.heaviest >= strips.total.div_ceil(count));
            }
        }
    }

    /// The least weight of the heaviest of `count` ranges, over every cut.
    fn lightest(weights: &[usize], count: usize) -> usize {
        if count == 1 {
            return weights.iter().sum();
        }
        (0..=weights.len())
            .map(|cut| {
                let first = weights[..cut].iter().sum();
                lightest(&weights[cut..], count - 1).max(first)
            })
            .min()
            .unwrap()
    }

    #[test]
    fn no_partition_has_a_lighter_heaviest_strip() {
        for code in 0..4usize.pow(6) {
            let weights = [0, 1, 2, 3, 4, 5].map(|i| [0, 1, 2, 9][code / 4usize.pow(i) % 4]);
            let row_ptr = pointers(weights);
            for count in 1..=4 {
                let strips = Strips::of_rows(&row_ptr, count);
                let best = lightest(&weights, count);
                assert_eq!(strips.heaviest, best, "{weights:?} in {count}");
                assert!(strips.bounds.len() <= count + 1);
            }
        }
    }

    #[test]
    fn evenly_weighted_rows_are_cut_at_equal_shares() {
        for rows in 1..=130 {
            for weight in [1, 6] {
                let row_ptr = pointers(vec![weight; rows]);
                for count in 1..=24 {
                    let mut bounds: Vec<_> =
                        (0..=count).map(|i| (rows * i).div_ceil(count)).collect();
                    bounds.dedup();
                    assert_eq!(Strips::of_rows(&row_ptr, count).bounds, bounds);
                }
            }
        }
    }

    /// The entries lie in the last two rows, the heavier last.
    #[test]
    fn a_heavy_last_row_leaves_the_others_to_another_strip() {
        let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let one = Fp::<7>::one();
        pool.install(|| {
            let caches = crate::tuning::host_caches();
            // The first row alone pays for the hand-over of two workers.
            let paying = 4 * caches.l1d / caches.line + 1;
            let cases = [(1, RowStrips::Rayon), (paying, RowStrips::Automatic)];
            let strips = cases.map(|(first, route)| {
                let cols = 2 * first;
                let entries = [first, cols].into_iter().enumerate();
                let entries = entries.flat_map(|(r, n)| (0..n).map(move |c| (r, c, one)));
                let a = SpFieldMatrix::from_coo(2, cols, entries);
                let routes = Routes::AUTOMATIC.with_row_strips(route);
                SPARSE_ROW_STRIPS.take();
                let y = routes.on(&a).matvec(&vec![one; cols].into());
                assert_eq!(y.as_slice(), [first, cols].map(|n| Fp::new(n as u64)));
                SPARSE_ROW_STRIPS.take()
            });
            assert_eq!(strips, [Some(2); 2]);
        });
    }

    #[test]
    fn a_product_splits_from_the_first_unit_count_that_pays() {
        for workers in [2, 4, 6, 12] {
            for (caller, h) in CALLERS.into_iter().zip([2, 3]) {
                let pool = pool(workers, caller);
                let threshold = h * workers * pool.caches.l1d / pool.caches.line;
                // Find the first size saving threshold + 1 cells.
                let saved = threshold + 1;
                let first = saved + saved.div_ceil(workers - 1);
                for cells in [first - 1, first] {
                    let strips =
                        RowStrips::Automatic.select(pool, cells, 1, |n| Strips::of_cells(cells, n));
                    assert_eq!(strips.is_some(), cells == first, "{workers} {caller:?}");
                }
            }
        }
    }

    #[test]
    fn preflight_uses_the_full_work_before_rounding_strips() {
        for (caller, h) in CALLERS.into_iter().zip([2, 3]) {
            let least = pool(2, caller);
            let threshold = 4 * h * least.caches.l1d / least.caches.line;
            assert!(!least.could_split(threshold, 1));
            assert!(!least.could_split(usize::MAX, 0));
            assert!(least.could_split(usize::MAX, 2));
            assert!(least.could_split(threshold + 1, 1));
            for workers in 2..=24 {
                let pool = pool(workers, caller);
                for cells in [threshold - 1, threshold, threshold + 1, threshold * 12] {
                    assert!(
                        !pool.pays(cells, cells.div_ceil(workers), 1)
                            || least.could_split(cells, 1)
                    );
                }
            }
        }
    }

    #[test]
    fn empty_rows_influence_cuts_but_save_no_products() {
        let single = pointers(std::iter::once(1024).chain([0; 1023]));
        let uneven = pointers([1, 3].into_iter().cycle().take(1024));
        for caller in CALLERS {
            for workers in [2, 4, 6, 12, 24] {
                let split = |ptr: &[usize], units: usize| {
                    RowStrips::Automatic
                        .select(pool(workers, caller), *ptr.last().unwrap(), units, |n| {
                            Strips::of_rows(ptr, n)
                        })
                        .is_some()
                };
                assert!(!split(&single, 16));
                assert!(!split(&[0; 65], 16));
                assert!(!split(&uneven, 0));
                assert!(split(&uneven, 128));
            }
        }
    }

    #[test]
    fn only_work_outside_the_busiest_strip_pays_for_a_split() {
        // A nonzero CSR origin, three entries on one side and one on the other.
        let ptr = [7, 10, 11];
        for (caller, h) in CALLERS.into_iter().zip([2, 3]) {
            let pool = pool(2, caller);
            let threshold = h * 2 * pool.caches.l1d / pool.caches.line;
            let split =
                |units| RowStrips::Automatic.select(pool, 4, units, |n| Strips::of_rows(&ptr, n));
            assert!(split(threshold).is_none());
            assert!(split(threshold + 1).is_some());
        }
    }

    #[test]
    fn saturated_product_bounds_reach_the_route_decision() {
        let value = Fp::<7>::one();
        for caller in CALLERS {
            let mut least = pool(2, caller);
            least.caches.l1d = usize::MAX;
            least.caches.line = 1;
            assert!(!least.could_split(0, usize::MAX));
            assert!(!least.could_split(1, usize::MAX - 1));
            for tower in [
                TowerPresentation::Native,
                TowerPresentation::Automatic,
                TowerPresentation::Flat,
            ] {
                let nested = tower.product_bound(&value, usize::MAX.saturating_mul(3));
                assert!(least.could_split(1, nested));
            }
        }
    }

    #[test]
    fn preflight_preserves_a_split_of_either_pass() {
        let small = SpFieldMatrix::<Fp<7>>::identity(2);
        let binary = SpFieldMatrix::<Gf2mWide<2, TwoWords>>::identity(4);
        // Conversion can dominate even when only two entries are read.
        let wide = SpFieldMatrix::from_coo(2, 1 << 16, [(0, 0, Fp::<7>::one())]);
        let tall = SpFieldMatrix::from_coo(1 << 16, 2, [(0, 0, Fp::<7>::one())]);
        let native = SpFieldMatrix::<ConstQuotient<8, Octic>>::identity(32);
        for caller in CALLERS {
            let least = pool(2, caller);
            assert!(!least.could_pay(&small, TowerPresentation::Automatic, 1));
            assert!(!least.could_pay(&binary, TowerPresentation::Automatic, 1));
            assert!(!least.could_pay(&wide, TowerPresentation::Flat, 0));
            assert!(least.could_pay(&binary, TowerPresentation::Native, usize::MAX));
            assert!(least.could_pay(&wide, TowerPresentation::Automatic, 1));
            assert!(least.could_pay(&tall, TowerPresentation::Automatic, 2));
            assert!(least.could_pay(&native, TowerPresentation::Automatic, 16));
        }
    }

    #[test]
    fn a_dominant_row_and_a_pool_of_one_stay_serial() {
        let row_ptr = pointers((0..64).map(|r| if r == 40 { 1 << 20 } else { 1 }));
        let rows = |n| Strips::of_rows(&row_ptr, n);
        for caller in CALLERS {
            let select = |route: RowStrips, workers| {
                route.select(pool(workers, caller), row_ptr[64], 1, rows)
            };
            assert!(select(RowStrips::Automatic, 6).is_none());
            assert!(select(RowStrips::Rayon, 6).is_some());
            assert!(select(RowStrips::Serial, 6).is_none());
            assert!(select(RowStrips::Rayon, 1).is_none());
        }
    }

    #[test]
    fn forced_strips_bypass_cost_but_respect_row_boundaries() {
        for caller in CALLERS {
            let select = |route: RowStrips, workers, offsets: &[usize]| {
                route.select(pool(workers, caller), *offsets.last().unwrap(), 1, |n| {
                    Strips::of_rows(offsets, n)
                })
            };
            assert!(select(RowStrips::Rayon, 2, &[0, 0, 2]).is_none());
            let rows = &[0, 1, 2, 12];
            assert!(select(RowStrips::Automatic, 3, rows).is_none());
            let split = select(RowStrips::Rayon, 3, rows).unwrap();
            assert_eq!(split.bounds, [0, 2, 3]);
            assert_eq!(split.heaviest, 10);
        }
    }

    #[test]
    fn admitted_vector_product_runs_on_two_threads_at_once() {
        let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        pool.install(|| {
            let caches = crate::tuning::host_caches();
            // Equal strips, each just over the two-worker hand-over cost.
            let half = 4 * caches.l1d / caches.line + 1;
            let order = 2 * half;
            let one = Fp::<7>::one();
            let a = SpFieldMatrix::from_coo(order, order, (0..order).map(|r| (r, r, one)));
            let plan = RowStrips::Automatic.plan_rows(&a.row_ptr, 1).unwrap();
            let both = std::sync::Barrier::new(2);
            let x = vec![one; order];
            let mut y = vec![Fp::zero(); order];
            plan.fill(1, &mut y, |rows, cells| {
                both.wait();
                let row_ptr = &a.row_ptr[rows.start..=rows.end];
                let csr = (row_ptr, &a.col_idx[..], &a.values[..]);
                csr_matvec_into(csr, &x, &Fp::zero(), |v| v, add_whole_product, cells);
                true
            });
            assert_eq!(SPARSE_ROW_STRIPS.take(), Some(2));
            assert_eq!(y, a.values);
            // The public products take that plan.
            let x = FieldVec::from(x);
            assert_eq!(a.matvec(&x).as_slice(), a.values);
            assert_eq!(SPARSE_ROW_STRIPS.take(), Some(2));
            let b = FieldMatrix::from_row_major(order, 1, x);
            assert_eq!(a.matmat(&b).as_data_slice(), a.values);
            assert_eq!(SPARSE_ROW_STRIPS.take(), Some(2));
        });
    }

    #[test]
    fn packing_preserves_each_row_strips_entry_range() {
        let pool = ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| {
            let ptr = pointers([0, 0, 1, 0, 63, 2, 0, 64, 0, 65, 1]);
            let plan = RowStrips::Rayon.plan_rows(&ptr, 1).unwrap();
            let entries = plan.entries(&ptr);
            let expected: Vec<_> = plan
                .strips
                .bounds
                .windows(2)
                .flat_map(|b| std::iter::repeat_n(ptr[b[0]], ptr[b[1]] - ptr[b[0]]))
                .collect();
            let actual = entries
                .cells(0, |range, out| {
                    out.fill(range.start);
                    true
                })
                .unwrap();
            assert_eq!(actual, expected);
        });
    }

    #[test]
    fn an_encoding_declines_when_one_strip_does() {
        let pool = ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let values: Vec<u32> = (0..65).collect();
        let encode = |bad: u32| {
            let code = |(): &mut (), &value: &u32| (value != bad).then_some(value);
            RowStrips::Rayon.encode(&values, 1, 0, || (), code)
        };
        pool.install(|| {
            assert_eq!(encode(65).as_deref(), Some(&values[..]));
            for bad in [0, 33, 64] {
                assert_eq!(encode(bad), None);
            }
        });
    }

    struct Square;
    impl ConstQuotientConfig<2> for Square {
        type BaseField = Fp<7>;
        const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
    }
    struct Octic;
    impl ConstQuotientConfig<8> for Octic {
        type BaseField = Fp<7>;
        const MODULUS: [Fp<7>; 8] = {
            let mut f = [Fp::new(0); 8];
            f[0] = Fp::new(3);
            f[1] = Fp::new(1);
            f
        };
    }
    struct Cubic;
    impl ConstQuotientConfig<3> for Cubic {
        type BaseField = Fp<251>;
        const MODULUS: [Fp<251>; 3] = [Fp::new(4), Fp::new(1), Fp::new(0)];
    }
    struct Word;
    impl Gf2mWideConfig<1> for Word {
        const M: usize = 16;
        const MODULUS: [u64; 1] = [0x100b];
    }
    struct TwoWords;
    impl Gf2mWideConfig<2> for TwoWords {
        const M: usize = 128;
        const MODULUS: [u64; 2] = [0x87, 0];
    }

    /// Strips of a forced product times a vector and times three columns.
    fn forced_strips<F: FiniteField>(one: F) -> [Option<usize>; 2] {
        let (order, width) = (40, 3);
        let entries = (0..order).flat_map(|r| [(r, r), (r, (r + 1) % order)]);
        let entries = entries.map(|(r, c)| (r, c, one.clone()));
        let a = SpFieldMatrix::from_coo(order, order, entries);
        let two = one.clone() + &one;
        let routes = Routes::AUTOMATIC.with_row_strips(RowStrips::Rayon);
        SPARSE_ROW_STRIPS.take();
        let y = routes.on(&a).matvec(&vec![one.clone(); order].into());
        assert!(y.as_slice().iter().all(|y| *y == two));
        let vector = SPARSE_ROW_STRIPS.take();
        let b = FieldMatrix::from_row_major(order, width, vec![one; order * width].into());
        let c = routes.on(&a).matmat(&b);
        assert!(c.as_data_slice().iter().all(|c| *c == two));
        [vector, SPARSE_ROW_STRIPS.take()]
    }

    #[test]
    fn prime_rows_charge_full_and_partial_vectors() {
        fn check<const P: u64>(available: bool) {
            let caches = crate::tuning::host_caches();
            // Two equal strips. At the two-worker hand-over limit one
            // additional partial vector must change the decision.
            let limit = 4 * caches.l1d / caches.line;
            for lanes in [1, 2] {
                let half = limit / lanes;
                let one = Fp::<P>::one();
                let a = SpFieldMatrix::from_coo(
                    2,
                    half,
                    (0..2).flat_map(|r| (0..half).map(move |c| (r, c, one))),
                );
                for width in (16 * lanes - 1)..=(16 * lanes + 1) {
                    let b =
                        FieldMatrix::from_row_major(half, width, vec![one; half * width].into());
                    let mut out = vec![Fp::<P>::zero(); 2 * width];
                    let used = Fp::<P>::try_simd_spmm(
                        a.as_raw_parts(),
                        b.as_data_slice(),
                        width,
                        &mut out,
                        RowStrips::Automatic,
                    );
                    assert_eq!(used, available);
                    let expected = vec![Fp::<P>::new(half as u64); 2 * width];
                    if used {
                        assert_eq!(out, expected);
                    }
                    let actual = a.matmat(&b);
                    assert_eq!(actual.as_data_slice(), expected);
                    let work = if used { width.div_ceil(16) } else { width };
                    let strips = if half * work > limit { 2 } else { 1 };
                    assert_eq!(SPARSE_ROW_STRIPS.take(), Some(strips), "p={P}, n={width}");
                }
            }
        }

        let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        pool.install(|| {
            check::<251>(crate::simd::maybe_fp_small().is_some());
            check::<65521>(crate::simd::maybe_fp_medium().is_some());
            check::<65537>(false);
        });
    }

    #[test]
    fn every_arithmetic_route_splits() {
        fn quotient<const P: u64>(monic: &[u64]) -> impl FiniteField {
            let modulus = monic.iter().map(|&c| Fp::<P>::new(c)).collect();
            let field = QuotientField::new(Fp::<P>::new(0), FieldPoly::new(modulus)).unwrap();
            field.element(vec![Fp::new(1)]).unwrap()
        }
        let pool = ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| {
            let strips = [
                forced_strips(ConstQuotient::<2, Square>::one()),
                forced_strips(ConstQuotient::<8, Octic>::one()),
                forced_strips(ConstQuotient::<3, Cubic>::one()),
                forced_strips(quotient::<7>(&[3, 6, 1])),
                forced_strips(quotient::<7>(&[3, 1, 0, 0, 0, 0, 0, 0, 1])),
                forced_strips(quotient::<251>(&[4, 1, 0, 1])),
                forced_strips(Gf2mWide::<1, Word>::one()),
                forced_strips(Gf2mWide::<2, TwoWords>::one()),
                forced_strips(Gf2mField::new(8, 0x11d).one()),
                forced_strips(Gf2mField_::<u32>::new(8, 0x11d).one()),
                forced_strips(Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b).one()),
                forced_strips(Fp::<7>::one()),
                forced_strips(Fp::<65521>::one()),
                forced_strips(Fp::<4_611_686_018_427_387_847>::one()),
            ];
            assert_eq!(strips, [[Some(4); 2]; 14]);
        });
    }

    /// Row r of the matrix reads the right rows r and r + 1. One right entry of
    /// another policy is read by a single strip of the partition that runs.
    #[test]
    fn one_mixed_strip_discards_the_rows_of_every_strip() {
        let order = 480;
        let field = Gf2mField::new(8, 0x11d);
        let strict = field.clone().with_resources(ResourcePolicy::Prohibit);
        let value = |i: usize| 1 + (i * 37 % 255) as u64;
        let entries = (0..order).flat_map(|r| {
            let field = &field;
            [r, (r + 1).min(order - 1) - usize::from(r + 1 == order)]
                .into_iter()
                .enumerate()
                .map(move |(i, c)| (r, c, field.element(value(2 * r + i))))
        });
        let a = SpFieldMatrix::from_coo(order, order, entries);
        for workers in [1, 2, 4, 6, 12] {
            let pool = ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap();
            let bounds = Strips::of_rows(&a.row_ptr, workers).bounds;
            for mixed in [0, workers / 2, workers - 1] {
                let odd = (bounds[mixed] + bounds[mixed + 1]) / 2;
                for width in [1, 3] {
                    let b: Vec<Gf2mElement> = (0..order * width)
                        .map(|i| if i / width == odd { &strict } else { &field }.element(value(i)))
                        .collect();
                    let handles = (&a.values[0], &b[a.col_idx[0] * width]);
                    // The first strip reads its odd entry behind the reference.
                    assert!(odd > 1);
                    let csr = (&a.row_ptr[..], &a.col_idx[..], &a.values[..]);
                    let outcomes: Vec<_> = bounds
                        .windows(2)
                        .map(|s| {
                            let mut out = vec![a.values[0].zero_like(); (s[1] - s[0]) * width];
                            let rows = s[0]..s[1];
                            Gf2mElement::try_one_policy_rows_unchecked(
                                csr, &b, width, handles, rows, &mut out,
                            )
                        })
                        .collect();
                    let expected: Vec<_> = (0..workers)
                        .map(|strip| match strip == mixed {
                            true => RowsOutcome::Mixed,
                            false => RowsOutcome::Matched,
                        })
                        .collect();
                    assert_eq!(outcomes, expected, "{workers} workers, entry {odd}");

                    let x = FieldVec::from(b.clone());
                    let dense = FieldMatrix::from_row_major(order, width, b.clone().into());
                    let product = |strips| {
                        let routes = Routes::AUTOMATIC.with_row_strips(strips);
                        if width == 1 {
                            routes.on(&a).matvec(&x)
                        } else {
                            routes.on(&a).matmat(&dense).into_row_major()
                        }
                    };
                    let mut sums = vec![strict.zero(); order * width];
                    for r in 0..order {
                        for (c, left) in a.row_iter(r) {
                            for lane in 0..width {
                                sums[r * width + lane] += &(left.clone() * &b[c * width + lane]);
                            }
                        }
                    }
                    let check = |caller: &str| {
                        let mut out = vec![field.zero(); order * width];
                        assert!(
                            !a.one_policy_product(RowStrips::Rayon, &b, width, &mut out),
                            "{caller}"
                        );
                        assert!(out.iter().all(FiniteField::is_zero));
                        for strips in [RowStrips::Serial, RowStrips::Automatic, RowStrips::Rayon] {
                            let product = product(strips);
                            assert_eq!(product.as_slice(), sums, "{caller}, {strips:?}");
                            let policies = product.as_slice().iter().map(|y| y.resource_policy());
                            assert!(policies.into_iter().all(|p| p == ResourcePolicy::Prohibit));
                        }
                    };
                    pool.install(|| check("on a worker"));
                    // The global pool of this process takes the strips here.
                    check("outside the pool");
                }
            }
        }
    }

    /// Native products whose rows alternate between none and eight entries.
    /// `element(f, seed)` is nonzero in one of four equal fields: the handles 0
    /// to 2 tie, and 3 prohibits tables.
    fn native_strips_match_serial_handles<F: FiniteField>(element: impl Fn(usize, usize) -> F) {
        let order = 96;
        // The strict entry: none, one stored row, or one right row.
        for (row, col) in [
            (None, None),
            (Some(1), None),
            (Some(order - 1), None),
            (None, Some(order / 2)),
        ] {
            let field = |strict: bool, i: usize| if strict { 3 } else { i % 3 };
            let entries = (1..order).step_by(2).flat_map(|r| {
                let element = &element;
                (0..8).map(move |i| {
                    let handle = field(row == Some(r) && i == 7, r / 2 + i);
                    (r, (r + i) % order, element(handle, 8 * r + i))
                })
            });
            let a = SpFieldMatrix::from_coo(order, order, entries);
            let strict = (row.is_some() || col.is_some()).then(|| element(3, 0));
            for width in [1, 3] {
                let b: Vec<F> = (0..order * width)
                    .map(|i| element(field(col == Some(i / width), i / width + 1), i))
                    .collect();
                let mut expected = Vec::new();
                for r in 0..order {
                    let mut row = a.row_iter(r).peekable();
                    let first = row.peek().map_or(&a.values[0], |(_, value)| value);
                    let mut sums = vec![strict.as_ref().unwrap_or(first).zero_like(); width];
                    for (c, left) in row {
                        for (lane, sum) in sums.iter_mut().enumerate() {
                            let right = b[c * width + lane].rebind_like(sum);
                            *sum += left.rebind_like(sum) * &right;
                        }
                    }
                    expected.extend(sums);
                }
                let x = FieldVec::from(b.clone());
                let dense = FieldMatrix::from_row_major(order, width, b.into());
                for workers in 1..=4 {
                    let bounds = Strips::of_rows(&a.row_ptr, workers).bounds;
                    assert_eq!(bounds.len(), workers + 1);
                    let starts = &bounds[1..workers];
                    assert!(workers == 1 || starts.iter().any(|r| a.row_iter(*r).next().is_none()));
                    let pool = ThreadPoolBuilder::new()
                        .num_threads(workers)
                        .build()
                        .unwrap();
                    pool.install(|| {
                        for route in [RowStrips::Serial, RowStrips::Automatic, RowStrips::Rayon] {
                            let case = format!(
                                "degree {}, strict row {row:?}, column {col:?}, width {width}, \
                                 {workers} workers, {route:?}",
                                expected[0].extension_degree()
                            );
                            let routes = Routes::AUTOMATIC.with_row_strips(route);
                            crate::field::resources::take_table_observations();
                            SPARSE_ROW_STRIPS.take();
                            let mut products = vec![(
                                routes.on(&a).matmat(&dense).into_row_major(),
                                SPARSE_ROW_STRIPS.take(),
                            )];
                            if width == 1 {
                                let product = routes.on(&a).matvec(&x);
                                products.push((product, SPARSE_ROW_STRIPS.take()));
                            }
                            if strict.is_some() {
                                let tables = crate::field::resources::take_table_observations();
                                assert_eq!(tables, Default::default(), "{case}");
                            }
                            for (product, strips) in products {
                                if route == RowStrips::Rayon {
                                    assert_eq!(strips, Some(workers), "{case}");
                                }
                                assert_eq!(product.as_slice(), expected, "{case}");
                                let mut cells = product.as_slice().iter().zip(&expected);
                                assert!(cells.all(|(y, e)| y.shares_handle(e)), "{case}");
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn native_runtime_strips_keep_the_handles_of_the_serial_product() {
        let policy = |f: usize| match f {
            3 => ResourcePolicy::Prohibit,
            _ => ResourcePolicy::Prepare,
        };
        let words = [0, 1, 2, 3]
            .map(|f| Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b).with_resources(policy(f)));
        native_strips_match_serial_handles(|f, seed| {
            words[f].element((seed as u128 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) % (1 << 64))
        });
        let bases = [0, 1, 2, 3].map(|f| Gf2mField::gf256().with_resources(policy(f)));
        // x³ − c with c no cube. The order 2²⁴ is too large for packed tables.
        let quotients = bases.each_ref().map(|base| {
            let modulus = vec![base.element(2), base.zero(), base.zero(), base.one()];
            QuotientField::new(base.zero(), FieldPoly::new(modulus)).unwrap()
        });
        native_strips_match_serial_handles(|f, seed| {
            let coordinate = |k| bases[f].element(1 + ((seed * 37 + k) % 255) as u64);
            quotients[f]
                .element([0, 91, 170].map(coordinate).to_vec())
                .unwrap()
        });
    }

    /// The strict entry lies in the first strip. The lane is that of the last
    /// one, whose own operands ask for the opposite dispatch.
    #[test]
    fn every_strip_takes_scalar_dispatch_from_the_resolved_handle() {
        use crate::gf2m::wide::{last_clmul_wide_lane, WideProductLane::Portable};
        use crate::primitive_polys::PrimitivePolynomialDatabase;

        let modulus = PrimitivePolynomialDatabase::standard_u128(65).unwrap();
        let field = Gf2mField_::<u128>::new(65, modulus);
        let high = 1 << 64;
        let _ = &field.element(high) * &field.element(2);
        let automatic = last_clmul_wide_lane();
        let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        for (forced, lane) in [(false, automatic), (true, Portable)] {
            let strict = field
                .clone()
                .with_resources(ResourcePolicy::Prohibit)
                .with_scalar_dispatch(forced);
            let loose = field.clone().with_scalar_dispatch(!forced);
            let entries = [(0, 0, strict.element(high)), (1, 1, loose.element(high))];
            let a = SpFieldMatrix::from_coo(2, 2, entries);
            let expected = &strict.element(high) * &strict.element(2);
            let x = FieldVec::from(vec![field.element(2); 2]);
            let b = FieldMatrix::from_row_major(2, 3, vec![field.element(2); 6].into());
            pool.install(|| {
                for (route, strips) in [(RowStrips::Serial, 1), (RowStrips::Rayon, 2)] {
                    let routes = Routes::AUTOMATIC.with_row_strips(route);
                    let check = |cells: &[Gf2mElement_<u128>]| {
                        assert_eq!(last_clmul_wide_lane(), lane, "{forced} {route:?}");
                        assert_eq!(SPARSE_ROW_STRIPS.take(), Some(strips));
                        for cell in cells {
                            assert_eq!(cell, &expected);
                            assert!(cell.shares_handle(&expected));
                        }
                    };
                    check(routes.on(&a).matvec(&x).as_slice());
                    check(routes.on(&a).matmat(&b).as_data_slice());
                }
            });
        }
    }

    /// Without a kernel the probe declines and no strip of it starts.
    #[test]
    fn a_field_without_the_kernel_starts_no_strips_of_it() {
        let field = Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b);
        let a = SpFieldMatrix::from_coo(9, 9, (0..9).map(|r| (r, r, field.one())));
        SPARSE_ROW_STRIPS.take();
        assert!(!a.one_policy_product(
            RowStrips::Rayon,
            &vec![field.one(); 9],
            1,
            &mut vec![field.zero(); 9]
        ));
        assert_eq!(SPARSE_ROW_STRIPS.take(), Some(1));
    }
}

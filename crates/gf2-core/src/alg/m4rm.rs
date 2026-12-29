//! GF(2) matrix multiplication with transposed-right batched parity for skinny
//! outputs and grouped M4RM (Method of the Four Russians) tables otherwise.

#[cfg(feature = "parallel")]
use crate::compute::Caller;
use crate::compute::RowStrips;
use crate::kernels::ops;
use crate::matrix::BitMatrix;
#[cfg(feature = "parallel")]
use crate::reference::BitBackend;
use crate::reference::{Choices, Ordinary};
#[cfg(feature = "parallel")]
use crate::tuning::M4rmSelectors;

use gf2_kernels_simd::ProductRows;

/// Geometry of a group of M4RM tables. Empty products have zero extents.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct M4rmScheduleRoute {
    table_width: usize,
    table_count: usize,
    row_block: usize,
}

impl M4rmScheduleRoute {
    /// Inner columns per full table.
    pub fn table_width(self) -> usize {
        self.table_width
    }

    /// Maximum number of tables applied together.
    pub fn table_count(self) -> usize {
        self.table_count
    }

    /// Maximum output rows sharing a table build within a worker.
    pub fn row_block(self) -> usize {
        self.row_block
    }

    fn group_width(self) -> usize {
        self.table_width * self.table_count
    }
}

/// Reports the schedule for inner dimension `k` and output width `n` when
/// skinny-output admission declines. A single inner column uses direct row XOR.
///
/// The cache model charges each row in whole backend vectors. A group fits a
/// destination and its selected sources in L1d and budgets half of L2 for
/// tables, with a minimum of one two-entry table. Each table targets at most
/// L1d and one entry per four inner columns to amortize the build on squares.
/// Blocks cover an L2 of output or an L1d of two-word index windows, whichever
/// gives more rows. [`crate::reference::M4rmShape`] overrides each extent independently.
#[must_use]
pub fn m4rm_schedule_route(k: usize, n: usize) -> M4rmScheduleRoute {
    schedule_dispatch(Ordinary, k, n)
}

pub(crate) fn schedule_dispatch(choice: impl Choices, k: usize, n: usize) -> M4rmScheduleRoute {
    let stride = n.div_ceil(64);
    schedule(
        choice,
        k,
        stride,
        ops::bind_vector_words(choice, stride),
        crate::tuning::host_caches(),
    )
}

fn schedule(
    choice: impl Choices,
    k: usize,
    stride: usize,
    vector_words: usize,
    caches: crate::compute::HostCaches,
) -> M4rmScheduleRoute {
    if k == 0 || stride == 0 {
        return M4rmScheduleRoute::default();
    }
    let bytes = stride.next_multiple_of(vector_words) * size_of::<u64>();
    let l1_rows = caches.l1d / bytes;
    let l2_rows = caches.l2 / bytes;
    let forced = choice.routes().m4rm;
    let count = forced.table_count.value().unwrap_or_else(|| {
        l1_rows
            .saturating_sub(1)
            .min(l2_rows / 4)
            .clamp(1, ProductRows::MAX_TABLES)
    });
    let width = forced
        .table_width
        .value()
        .unwrap_or_else(|| {
            // Two reads and a write per built entry, then one source read per lookup.
            let entries = l1_rows.min(l2_rows / (2 * count)).min(k / 4);
            (entries.max(2).ilog2() as usize).min(ProductRows::MAX_WIDTH)
        })
        .min(k);
    let window_rows = caches.l1d / (2 * size_of::<u64>());
    M4rmScheduleRoute {
        table_width: width,
        table_count: count.min(k.div_ceil(width)),
        row_block: forced
            .row_block
            .value()
            .unwrap_or(l2_rows.max(window_rows).max(1)),
    }
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static M4RM_EFFECTIVE_SCHEDULE_OBSERVATION: std::cell::Cell<M4rmEffectiveScheduleObservation> =
        const { std::cell::Cell::new(M4rmEffectiveScheduleObservation::None) };
    pub(crate) static M4RM_ROW_STRIPS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only observation of a fully completed production M4RM schedule.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum M4rmEffectiveScheduleObservation {
    /// No multiplication has completed since the observation was reset.
    None,
    /// One multiplication completed with the enclosed effective schedule.
    Completed(M4rmScheduleRoute),
    /// A serial transposed-right parity product completed.
    Parity,
}

/// Clears the calling thread's completed product observation and its row strips.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_m4rm_effective_schedule_observation() {
    M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.set(M4rmEffectiveScheduleObservation::None);
    M4RM_ROW_STRIPS.set(None);
}

/// Reads the effective schedule of the most recent completed multiplication.
///
/// Call this after exactly one [`multiply`] following
/// [`reset_m4rm_effective_schedule_observation`]. The observation is local to
/// the calling thread.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn m4rm_effective_schedule_observation() -> M4rmEffectiveScheduleObservation {
    M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.with(std::cell::Cell::get)
}

/// Row strips of the most recent product the calling thread completed since
/// [`reset_m4rm_effective_schedule_observation`]. One strip is the serial
/// route.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[must_use]
pub fn m4rm_row_strips_observation() -> Option<usize> {
    M4RM_ROW_STRIPS.get()
}

/// Reference Gray-table builder: `table[i]` is the XOR of the rows of `b`,
/// counted from `row_start`, that the bits of `i` select.
#[cfg(test)]
fn build_gray_table(b: &BitMatrix, row_start: usize, k_block: usize, n: usize) -> Vec<Vec<u64>> {
    let table_size = 1usize << k_block;
    let stride_words = if n == 0 { 0 } else { n.div_ceil(64) };

    let mut table = vec![vec![0u64; stride_words]; table_size];

    // Gray code G(i) = i ^ (i >> 1): consecutive codes differ in one bit, so
    // each entry costs one row XOR.
    let mut current = vec![0u64; stride_words];
    let mut prev_gray = 0usize;
    table[0].copy_from_slice(&current);

    for i in 1..table_size {
        let curr_gray = i ^ (i >> 1);
        let diff = prev_gray ^ curr_gray;
        let bit_pos = diff.trailing_zeros() as usize;
        if row_start + bit_pos < b.rows() {
            let row_words = b.row_words(row_start + bit_pos);
            crate::kernels::ops::xor_inplace(&mut current, row_words);
        }
        table[curr_gray].copy_from_slice(&current);

        prev_gray = curr_gray;
    }

    table
}

/// Builds combinations of `width` rows starting at `start`, treating absent
/// rows as zero. Entry `i` is the XOR selected by the bits of `i`.
///
/// # Panics
///
/// Panics before storing if the table size overflows or the buffer is short.
#[doc(hidden)]
pub fn build_gray_table_flat(b: &BitMatrix, start: usize, width: usize, buffer: &mut [u64]) {
    build_gray_table_dispatch(Ordinary, b, start, width, buffer);
}

pub(crate) fn build_gray_table_dispatch(
    choice: impl Choices,
    b: &BitMatrix,
    start: usize,
    width: usize,
    buffer: &mut [u64],
) {
    let stride = b.stride_words();
    if stride == 0 {
        return;
    }
    let size = u32::try_from(width)
        .ok()
        .and_then(|shift| 1usize.checked_shl(shift))
        .expect("build_gray_table_flat: 2^k_block overflows usize");
    gf2_kernels_simd::m4rm::assert_gray_build_lengths(
        "build_gray_table_flat",
        buffer.len(),
        0,
        stride,
        size,
        0,
    );
    build_table(
        b,
        start,
        width,
        buffer,
        ops::extend_table_kernel(choice, stride),
    );
}

fn build_table(
    b: &BitMatrix,
    start: usize,
    width: usize,
    table: &mut [u64],
    kernel: Option<gf2_kernels_simd::ExtendTableRowsFn>,
) {
    let stride = b.stride_words();
    table[..stride].fill(0);
    for bit in 0..width {
        if bit < b.rows().saturating_sub(start) {
            ops::extend_table_rows(kernel, table, stride, bit, b.row_words(start + bit));
        } else {
            let (lo, hi) = table.split_at_mut(stride << bit);
            hi[..lo.len()].copy_from_slice(lo);
        }
    }
}

/// Multiplies two matrices over GF(2) on the calling thread. Skinny-output
/// admission runs first. An admitted product uses serial batched parity.
/// Other products use the serial M4RM schedule. The `BitMatrix`
/// multiplication operator and `CpuBackend::matmul` consider Rayon row
/// strips, with the `parallel` feature, only after skinny admission declines.
///
/// Computes C = A × B where A is m×k and B is k×n, producing C which is m×n.
///
/// # Panics
///
/// Panics if the number of columns in A doesn't match the number of rows in B.
pub fn multiply(a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    multiply_serial(Ordinary, a, b)
}

/// [`multiply`] under the choices of one call.
pub(crate) fn multiply_serial(choice: impl Choices, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    multiply_with_row_strips(choice, a, b, RowStrips::Serial)
}

/// Forces the baseline M4RM product and partitions its output rows over the
/// current Rayon pool, including a single-worker pool.
///
/// # Panics
///
/// Panics if the inner dimensions differ.
#[doc(hidden)]
#[cfg(all(feature = "parallel", any(test, feature = "test-support")))]
pub fn multiply_parallel_for_test(a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    multiply_with_row_strips(Ordinary, a, b, RowStrips::Rayon)
}

/// Admitted skinny products run serially. Other products select the M4RM
/// schedule and then select row strips for the current Rayon pool. The
/// `BitMatrix` multiplication operator routes here.
#[cfg(feature = "parallel")]
pub(crate) fn multiply_automatic(choice: impl Choices, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    multiply_with_row_strips(choice, a, b, RowStrips::Automatic)
}

/// Row strips for an M4RM product on a pool of `workers`. One strip means the
/// serial route.
///
/// The candidate is the most strips `n`, up to one per worker, that each cover
/// their own table builds: a strip's output traffic, a read and a write of each
/// row per table group, is at least the bytes of the tables it builds. Direct
/// row XOR, the route of a single inner column, builds no tables, and each strip
/// initializes at least an L2 of output. The hand-over condition applies to it
/// as well.
///
/// The product takes those strips if the lookup work that leaves the caller
/// exceeds the hand-over of [`Caller::split_pays`],
/// `W * (n - 1) / n > h * workers * L1d`. Each grouped lookup charges
/// at least the cache lines of its source row. The structural default also
/// charges for index and source-access operations relative to a line's worth
/// of words. A direct XOR or a forced SIMD threshold uses the line charge.
/// The strips count as equal, although their heights can differ by one row.
/// The hand-over grows with the pool, so a small product can be parallel on a
/// small pool and serial on a larger one.
///
/// [`M4rmSelectors::with_parallel_min_worker_bytes`] replaces the strip minimum
/// and the hand-over condition.
#[cfg(feature = "parallel")]
fn select_row_strips(
    m4rm: &M4rmSelectors,
    choice: impl Choices,
    (rows, inner, cols): (usize, usize, usize),
    route: M4rmScheduleRoute,
    workers: usize,
    caller: Caller,
    caches: crate::compute::HostCaches,
) -> usize {
    if workers < 2 || route.table_width == 0 {
        return 1;
    }
    let row_words = cols.div_ceil(64);
    let row_bytes = (row_words * size_of::<u64>()) as u128;
    let passes = match inner {
        1 => 1,
        _ => 2 * inner.div_ceil(route.group_width()) as u128,
    };
    let traffic = |rows: usize| passes * rows as u128 * row_bytes;
    let entries = (inner.div_ceil(route.table_width) as u128) << route.table_width;
    let minimum = |strip_rows: usize| match m4rm.parallel_min_worker_bytes() {
        Some(bytes) => bytes.get() as u128,
        None if inner == 1 => caches.l2 as u128,
        None => entries * row_bytes * strip_rows.div_ceil(route.row_block) as u128,
    };
    // A one-block strip has the smallest minimum, which bounds the search.
    let fewest_rows = minimum(1).div_ceil(traffic(1)).max(1);
    let fitting = usize::try_from(rows as u128 / fewest_rows).unwrap_or(rows);
    let strips = (2..=workers.min(fitting))
        .rev()
        .find(|&strips| {
            // The heights of the partition, which can lie in different row blocks.
            [rows / strips, rows.div_ceil(strips)]
                .iter()
                .all(|&strip_rows| traffic(strip_rows) >= minimum(strip_rows))
        })
        .unwrap_or(1);
    if strips == 1 || m4rm.parallel_min_worker_bytes().is_some() {
        return strips;
    }
    let line = caches.line.max(1) as u128;
    let lookups = rows as u128 * inner.div_ceil(route.table_width) as u128;
    let (num, den) = lookup_charge(
        row_words,
        caches.line,
        inner,
        choice.routes().bit_backend,
        |words| ops::bind_vector_words(choice, words),
    );
    let work = lookups.saturating_mul(line * num);
    if caller.split_pays(work, strips as u128, 1, workers, caches.l1d as u128 * den) {
        strips
    } else {
        1
    }
}

/// Cache lines charged per lookup as an exact ratio.
#[cfg(feature = "parallel")]
fn lookup_charge(
    row_words: usize,
    line_bytes: usize,
    inner: usize,
    backend: BitBackend,
    vector_words: impl Fn(usize) -> usize,
) -> (u128, u128) {
    let word_bytes = size_of::<u64>();
    let line_bytes = line_bytes.max(1);
    let whole_lines = (row_words * word_bytes).div_ceil(line_bytes) as u128;
    // A u32 byte count bounds the operation count of a line below 2^30.
    if inner == 1
        || matches!(backend, BitBackend::SimdFrom(_))
        || line_bytes > u32::MAX as usize
        || !line_bytes.is_multiple_of(word_bytes)
    {
        return (whole_lines, 1);
    }
    let line_words = line_bytes / word_bytes;
    let operations = |words| {
        let vector = vector_words(words);
        // Shift, mask and scale the index, then read the vectors and tail words.
        3 + (words / vector) as u128 + (words % vector) as u128
    };
    let row_ops = operations(row_words);
    let line_ops = operations(line_words);
    if row_ops > whole_lines * line_ops {
        (row_ops, line_ops)
    } else {
        (whole_lines, 1)
    }
}

fn parity_params(inner: usize, group: usize, l1d: usize) -> crate::tuning::SkinnyOutputParams {
    crate::tuning::SkinnyOutputParams {
        auto_enabled: true,
        min_rows: 64,
        min_inner: 64,
        min_cols: 1,
        max_cols: 64,
        cols_per_group: group,
        bytes_per_group: group * size_of::<u64>(),
        resident_depth: inner.div_ceil(64),
        padded_output: false,
        max_bytes: l1d / 2,
    }
}

pub(crate) fn multiply_with_row_strips(
    choice: impl Choices,
    a: &BitMatrix,
    b: &BitMatrix,
    row_strips: RowStrips,
) -> BitMatrix {
    let m = a.rows();
    let k = a.cols();
    let n = b.cols();

    assert_eq!(
        k,
        b.rows(),
        "incompatible dimensions: A is {}×{} but B is {}×{}",
        m,
        k,
        b.rows(),
        n
    );

    if m == 0 || k == 0 || n == 0 {
        return BitMatrix::zeros(m, n);
    }

    let tuning = crate::tuning::active();
    #[cfg(feature = "simd")]
    let kernel = crate::simd::maybe_simd().map(|bundle| bundle.batched_parity_fn);
    #[cfg(not(feature = "simd"))]
    let kernel = None;
    let group = if kernel.is_some() { 4 } else { 1 };
    let params = parity_params(k, group, crate::tuning::host_caches().l1d);
    let options = choice
        .routes()
        .skinny_output
        .over(tuning.gemm().skinny_output_max_bytes());
    #[cfg(all(feature = "parallel", any(test, feature = "test-support")))]
    let options = if matches!(row_strips, RowStrips::Rayon) {
        crate::tuning::SkinnyOutputGemm {
            route: crate::tuning::SkinnyOutputRoute::Baseline,
            ..options
        }
    } else {
        options
    };
    // The transpose is also the upper bound on interleaved storage. Forced
    // parity skips the cache budget but still needs a representable allocation.
    let transpose_fits = n
        .checked_mul(params.resident_depth)
        .is_some_and(|words| words <= isize::MAX as usize / size_of::<u64>());
    if transpose_fits && crate::tuning::admit_skinny_output((m, k, n), options, params) {
        let result = a.mul_batched_parity(b, kernel, tuning.bit_matrix());
        #[cfg(any(test, feature = "test-support"))]
        {
            M4RM_ROW_STRIPS.set(Some(1));
            M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.set(M4rmEffectiveScheduleObservation::Parity);
        }
        return result;
    }

    #[cfg(feature = "parallel")]
    let m4rm = tuning.m4rm();
    let route = schedule_dispatch(choice, k, n);
    let strips = match row_strips {
        RowStrips::Serial => 1,
        #[cfg(not(feature = "parallel"))]
        RowStrips::Automatic | RowStrips::Rayon => 1,
        #[cfg(feature = "parallel")]
        RowStrips::Automatic => select_row_strips(
            m4rm,
            choice,
            (m, k, n),
            route,
            rayon::current_num_threads(),
            Caller::current(),
            crate::tuning::host_caches(),
        ),
        #[cfg(feature = "parallel")]
        RowStrips::Rayon => rayon::current_num_threads(),
    };
    let result = multiply_groups(choice, a, b, route, strips);
    #[cfg(any(test, feature = "test-support"))]
    M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.set(M4rmEffectiveScheduleObservation::Completed(route));
    result
}

fn multiply_groups(
    choice: impl Choices,
    a: &BitMatrix,
    b: &BitMatrix,
    route: M4rmScheduleRoute,
    strips: usize,
) -> BitMatrix {
    if a.cols() == 1 {
        return a.mul_row_xor_dispatch(choice, b, strips);
    }
    let mut c = BitMatrix::zeros(a.rows(), b.cols());
    if a.rows() == 0 || route.table_width == 0 {
        return c;
    }
    let stride = b.stride_words();
    let extend = ops::extend_table_kernel(choice, stride);
    let xor = ops::bind_xor_product_rows(choice, stride);
    let width = route.table_width;
    let table_words = stride << width;
    let alignment = ops::bind_vector_words(choice, stride);
    c.for_each_row_strip(strips, |first, output| {
        #[cfg(all(test, feature = "parallel"))]
        if strips > 1 {
            tests::strip_rendezvous();
        }
        // Align the table base so vector-sized rows avoid split loads.
        // Partial vectors keep the matrix stride.
        let mut storage = Vec::new();
        let tables = super::aligned_words(&mut storage, route.table_count * table_words, alignment);
        let block_words = route.row_block.min(output.len() / stride) * stride;
        for (block, rows) in output.chunks_mut(block_words).enumerate() {
            let lhs = a.row_words_block(first + block * route.row_block, rows.len() / stride);
            for start in (0..a.cols()).step_by(route.group_width()) {
                let bits = route.group_width().min(a.cols() - start);
                let used = bits.div_ceil(width);
                for (i, table) in tables.chunks_exact_mut(table_words).take(used).enumerate() {
                    // Duplicating entries for absent rows makes left padding immaterial.
                    build_table(b, start + i * width, width, table, extend);
                }
                xor(
                    rows,
                    ProductRows {
                        left: lhs,
                        left_stride: a.stride_words(),
                        start,
                        tables,
                        stride,
                        width,
                        count: used,
                    },
                );
            }
        }
    });
    c.mask_padding_bits();
    c
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::kernels::ops::xor_inplace;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    #[cfg(feature = "parallel")]
    #[test]
    fn library_pool_wait_preserves_m4rm_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || {
                M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.set(M4rmEffectiveScheduleObservation::Parity);
                M4RM_ROW_STRIPS.set(Some(4));
            },
            || {
                M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.set(M4rmEffectiveScheduleObservation::None);
                M4RM_ROW_STRIPS.set(Some(1));
            },
            || {
                (
                    M4RM_EFFECTIVE_SCHEDULE_OBSERVATION.get(),
                    M4RM_ROW_STRIPS.get(),
                )
            },
        );
    }

    #[cfg(feature = "parallel")]
    use crate::reference::{Extent, M4rmShape, Routes};

    #[cfg(feature = "parallel")]
    fn route_for(block: usize, fixed: bool) -> Routes {
        let exact = |n| Extent::Exactly(NonZeroUsize::new(n).unwrap());
        let mut shape = M4rmShape::AUTOMATIC.with_row_block(exact(block));
        if fixed {
            shape = shape.with_table_width(exact(4)).with_table_count(exact(4));
        }
        Routes::AUTOMATIC.with_m4rm(shape)
    }

    #[cfg(feature = "parallel")]
    fn conservative_m4rm() -> &'static M4rmSelectors {
        crate::tuning::CoreTuning::CONSERVATIVE.m4rm()
    }

    #[test]
    fn binary_skinny_output_auto_admission_inventory() {
        use crate::tuning::{admit_skinny_output, SkinnyOutputGemm};

        // Distinct dense GF(2) products in the matmul and M4RM benches,
        // plus the two reference-window rectangles.
        for (shape, admitted) in [
            ((1024, 1024, 8), true),
            ((1024, 1024, 32), true),
            // Additional benchmark-window guard for @/issue/0598cfec.
            ((64, 64, 64), true),
            ((128, 128, 128), false),
            ((256, 256, 256), false),
            ((512, 512, 512), false),
            ((1024, 1024, 1024), false),
            ((2048, 2048, 2048), false),
            ((4096, 4096, 4096), false),
            ((8192, 8192, 8192), false),
            ((100, 200, 100), false),
            ((256, 128, 256), false),
            ((512, 256, 512), false),
            ((512, 1, 8192), false),
        ] {
            for group in [1, 4] {
                let params = parity_params(shape.1, group, 32 << 10);
                assert_eq!(
                    admit_skinny_output(shape, SkinnyOutputGemm::default(), params),
                    admitted,
                    "{shape:?}, group {group}"
                );
            }
        }
    }

    #[test]
    fn geometry_respects_cache_capacity_and_vector_rounding() {
        let caches = crate::compute::HostCaches {
            l1d: 1024,
            l2: 8192,
            line: 64,
        };
        let resolve = |stride, lanes| schedule(Ordinary, 1024, stride, lanes, caches);
        assert_eq!(resolve(5, 4), resolve(8, 1));
        assert!(resolve(5, 1).row_block() > resolve(5, 4).row_block());
        assert_eq!(resolve(8, 4).table_count(), ProductRows::MAX_TABLES);
        assert_eq!(resolve(8, 4).table_width(), 3);
        assert_eq!(resolve(32, 4).table_count(), 3);
        assert_eq!(resolve(256, 4).table_count(), 1);
        assert_eq!(resolve(256, 4).table_width(), 1);
        assert_eq!(resolve(0, 4), M4rmScheduleRoute::default());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn strip_minimum_counts_group_passes_builds_and_caches() {
        use std::num::NonZeroUsize;
        let m4rm = M4rmSelectors::default();
        let route = schedule_dispatch(route_for(64, true), 64, 65);
        let caches = |l1d, l2| crate::compute::HostCaches { l1d, l2, line: 64 };
        let strips = |rows, workers, l1d, tuning: &M4rmSelectors| {
            let caches = caches(l1d, usize::MAX);
            select_row_strips(
                tuning,
                Ordinary,
                (rows, 64, 65),
                route,
                workers,
                Caller::PoolWorker,
                caches,
            )
        };
        // Four passes read and write 32 rows per strip against 16 tables of 16 entries.
        assert_eq!(strips(63, 2, 1, &m4rm), 1);
        assert_eq!(strips(64, 2, 1, &m4rm), 2);
        assert_eq!(strips(64, 1, 1, &m4rm), 1);
        assert_eq!(strips(96, 12, 1, &m4rm), 3);
        // Blocks of 40 rows make a 50-row strip build twice, which takes 64
        // rows to cover, and leave a 33-row strip at one build.
        let blocks = schedule_dispatch(route_for(40, true), 64, 65);
        let worker = Caller::PoolWorker;
        let short_strips = |workers| {
            select_row_strips(
                &m4rm,
                Ordinary,
                (100, 64, 65),
                blocks,
                workers,
                worker,
                caches(1, 1),
            )
        };
        assert_eq!([1, 2, 3, 12].map(short_strips), [1, 1, 3, 3]);
        // A row block covers its tables with 256 rows. Nine strips of 4033 rows
        // include one of 449 rows, which builds twice and needs 512. Eight strips
        // of 504 rows need as many.
        for caller in CALLERS {
            let selected = strips_on(
                GEOMETRIES[0],
                &m4rm,
                route_for(448, false),
                (4033, 333, 1025),
                9,
                caller,
            );
            assert_eq!(selected, 7, "{caller:?}");
        }
        // The hand-over decides between the strips that fit and the serial route.
        assert_eq!(strips(128, 12, 1, &m4rm), 4);
        assert_eq!(strips(128, 12, usize::MAX, &m4rm), 1);
        // Direct row XOR writes 1024 rows of 512 bytes per 512 KiB.
        let direct = schedule_dispatch(route_for(64, true), 1, 4096);
        let direct_strips = |rows| {
            select_row_strips(
                &m4rm,
                Ordinary,
                (rows, 1, 4096),
                direct,
                12,
                worker,
                caches(1, 512 << 10),
            )
        };
        assert_eq!([2047, 2048, 4096].map(direct_strips), [1, 2, 4]);
        let low = m4rm
            .clone()
            .with_parallel_min_worker_bytes(NonZeroUsize::new(1));
        assert_eq!(strips(2, 2, usize::MAX, &low), 2);
        assert_eq!(strips(1, 2, usize::MAX, &low), 1);
        let high = m4rm.with_parallel_min_worker_bytes(NonZeroUsize::new(usize::MAX));
        assert_eq!(strips(64, 2, 1, &high), 1);
    }

    /// Cache and vector geometries that stand in for the host's.
    #[cfg(feature = "parallel")]
    const GEOMETRIES: [(usize, usize, usize); 4] = [
        (32 << 10, 512 << 10, 4),
        (48 << 10, 1 << 20, 8),
        (32 << 10, 256 << 10, 1),
        (4 << 10, 16 << 10, 2),
    ];

    #[cfg(feature = "parallel")]
    const CALLERS: [Caller; 2] = [Caller::PoolWorker, Caller::OutsidePool];

    /// Row strips that automatic selection gives a product on a host with the
    /// injected (L1d bytes, L2 bytes, vector words). The width sets the
    /// table schedule; the lookup charge uses the active backend resolver.
    #[cfg(feature = "parallel")]
    fn strips_on(
        (l1d, l2, vector_words): (usize, usize, usize),
        m4rm: &M4rmSelectors,
        choice: Routes,
        shape: (usize, usize, usize),
        workers: usize,
        caller: Caller,
    ) -> usize {
        let caches = crate::compute::HostCaches { l1d, l2, line: 64 };
        let (_, k, n) = shape;
        let route = schedule(choice, k, n.div_ceil(64), vector_words, caches);
        select_row_strips(m4rm, choice, shape, route, workers, caller, caches)
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn square_products_select_strips_for_each_pool() {
        let pools = [1, 2, 4, 6, 12];
        for geometry in &GEOMETRIES[..2] {
            for (order, expected) in [
                // One strip needs all 1024 rows to cover its 128 tables of 256 entries.
                (1024, [1, 1, 1, 1, 1]),
                // A strip needs 507 rows, so four fit.
                (2048, [1, 2, 4, 4, 4]),
                // A strip needs 255 rows, so sixteen fit.
                (4096, [1, 2, 4, 6, 12]),
            ] {
                for caller in CALLERS {
                    let selected = pools.map(|workers| {
                        let shape = (order, order, order);
                        strips_on(
                            *geometry,
                            conservative_m4rm(),
                            Routes::AUTOMATIC,
                            shape,
                            workers,
                            caller,
                        )
                    });
                    assert_eq!(
                        selected, expected,
                        "order {order}, {caller:?}, {geometry:?}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn square_products_keep_the_existing_pool_reversals() {
        let geometries = GEOMETRIES
            .into_iter()
            .chain([(64 << 10, 256 << 10, 1), (96 << 10, 256 << 10, 4)]);
        let pools = [
            1, 2, 4, 12, 24, 48, 49, 97, 98, 146, 147, 1171, 1172, 1757, 1758,
        ];
        let m4rm = conservative_m4rm();
        let mut reversals = 0;
        for (l1d, l2, lanes) in geometries {
            for order in [1024_usize, 2048, 4096] {
                let words = order / 64;
                let shape = (order, order, order);
                for line in [8, 24, 32, 64, 128, 256] {
                    let vector = |width| if width < lanes { 1 } else { lanes };
                    assert_eq!(
                        lookup_charge(words, line, order, BitBackend::Automatic, vector),
                        ((words * size_of::<u64>()).div_ceil(line) as u128, 1)
                    );
                    let caches = crate::compute::HostCaches { l1d, l2, line };
                    let route = schedule(Ordinary, order, words, lanes, caches);
                    let line_work = order as u128
                        * order.div_ceil(route.table_width()) as u128
                        * (words * size_of::<u64>()).div_ceil(line) as u128
                        * line as u128;
                    for (caller, handovers) in CALLERS.into_iter().zip([2, 3]) {
                        let mut previous = 1;
                        for workers in pools {
                            let geometry_only = crate::compute::HostCaches { l1d: 0, ..caches };
                            let fit = select_row_strips(
                                m4rm,
                                Ordinary,
                                shape,
                                route,
                                workers,
                                caller,
                                geometry_only,
                            );
                            let leaves_caller = line_work * (fit as u128 - 1);
                            let handover = handovers * workers as u128 * l1d as u128 * fit as u128;
                            let expected = if leaves_caller > handover { fit } else { 1 };
                            let strips = select_row_strips(
                                m4rm, Ordinary, shape, route, workers, caller, caches,
                            );
                            assert_eq!(
                                strips, expected,
                                "{order}, {workers}, {caches:?}, {caller:?}"
                            );
                            reversals += usize::from(previous > 1 && strips == 1);
                            previous = strips;
                        }
                    }
                }
            }
        }
        assert!(reversals > 0);
    }

    /// Small products split on small pools and turn serial as the pool grows,
    /// from outside the pool earlier than on a worker.
    #[cfg(feature = "parallel")]
    #[test]
    fn small_products_split_until_the_pool_outgrows_their_lookups() {
        let pools = [1, 2, 4, 6, 12, 24];
        for (shape, on_worker, outside) in [
            ((128, 8, 64), [1; 6], [1; 6]),
            ((512, 8, 128), [1; 6], [1; 6]),
            ((1024, 8, 64), [1, 2, 4, 6, 1, 1], [1, 2, 1, 1, 1, 1]),
            ((2048, 8, 64), [1, 2, 4, 6, 12, 1], [1, 2, 4, 6, 1, 1]),
            // Four passes over 64 rows cover 16 tables of 16 entries.
            ((512, 64, 128), [1, 2, 4, 6, 1, 1], [1, 2, 1, 1, 1, 1]),
            ((4096, 256, 256), [1, 2, 4, 6, 12, 17], [1, 2, 4, 6, 12, 17]),
        ] {
            for (caller, expected) in CALLERS.into_iter().zip([on_worker, outside]) {
                let selected = pools.map(|workers| {
                    strips_on(
                        GEOMETRIES[0],
                        conservative_m4rm(),
                        Routes::AUTOMATIC,
                        shape,
                        workers,
                        caller,
                    )
                });
                assert_eq!(selected, expected, "{shape:?}, {caller:?}");
            }
        }
    }

    /// The gate is strict and exact. Each row looks up 16 tables in one cache
    /// line, 1 KiB, and one of two strips leaves the caller, so 128 rows move
    /// the two L1ds that each hand-over to a pool of two costs. A worker pays two
    /// hand-overs and an outside caller three.
    #[cfg(feature = "parallel")]
    #[test]
    fn products_split_only_above_the_hand_over_of_their_caller() {
        use std::num::NonZeroUsize;
        let m4rm = M4rmSelectors::default();
        for (caller, limit) in CALLERS.into_iter().zip([256, 384]) {
            let strips = |m4rm: &M4rmSelectors, rows| {
                strips_on(
                    GEOMETRIES[0],
                    m4rm,
                    route_for(64, true),
                    (rows, 64, 128),
                    2,
                    caller,
                )
            };
            assert_eq!(strips(&m4rm, limit), 1, "{caller:?}");
            assert_eq!(strips(&m4rm, limit + 1), 2, "{caller:?}");
            // An explicit minimum replaces the gate as well.
            let explicit = m4rm
                .clone()
                .with_parallel_min_worker_bytes(NonZeroUsize::new(1));
            assert_eq!(strips(&explicit, 2), 2, "{caller:?}");
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn narrow_lookups_pay_the_exact_handover() {
        if [3, 8].map(|words| ops::bind_vector_words(Ordinary, words)) != [1, 4] {
            return;
        }
        let choice = route_for(64, true);
        let caches = crate::compute::HostCaches {
            l1d: 24 << 10,
            l2: 512 << 10,
            line: 64,
        };
        let route = schedule(choice, 64, 3, 1, caches);
        // Each row looks up 16 tables at 6/5 of a line. Half the work
        // equals the hand-over at 160 rows on a worker and 240 outside.
        for (caller, limit) in CALLERS.into_iter().zip([160, 240]) {
            let strips = |rows| {
                select_row_strips(
                    conservative_m4rm(),
                    choice,
                    (rows, 64, 192),
                    route,
                    2,
                    caller,
                    caches,
                )
            };
            assert_eq!(strips(limit), 1, "{caller:?}");
            assert_eq!(strips(limit + 1), 2, "{caller:?}");
            // The same widths under a forced threshold charge only one line.
            let forced = choice.with_bit_backend(BitBackend::SimdFrom(4));
            let forced_strips = |rows| {
                select_row_strips(
                    conservative_m4rm(),
                    forced,
                    (rows, 64, 192),
                    route,
                    2,
                    caller,
                    caches,
                )
            };
            let line_limit = limit * 6 / 5;
            assert_eq!(forced_strips(line_limit), 1, "{caller:?}");
            assert_eq!(forced_strips(line_limit + 1), 2, "{caller:?}");
            let large_l1d = crate::compute::HostCaches {
                l1d: usize::MAX,
                ..caches
            };
            assert_eq!(
                select_row_strips(
                    conservative_m4rm(),
                    choice,
                    (limit + 1, 64, 192),
                    route,
                    2,
                    caller,
                    large_l1d
                ),
                1
            );
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn lookup_charge_uses_the_structural_vector_threshold() {
        let scalar = |_| 1;
        let vector = |words| if words < 4 { 1 } else { 4 };
        let tuned = |words| if words < 32 { 1 } else { 4 };
        let charge = |words, line| lookup_charge(words, line, 64, BitBackend::Automatic, vector);
        assert_eq!(
            [3, 5, 6, 7, 8, 9].map(|words| charge(words, 64)),
            [(6, 5), (1, 1), (6, 5), (7, 5), (1, 1), (2, 1)]
        );
        assert_eq!(
            lookup_charge(7, 64, 64, BitBackend::Automatic, scalar),
            (1, 1)
        );
        assert_eq!(
            lookup_charge(7, 64, 1, BitBackend::Automatic, vector),
            (1, 1)
        );
        assert_eq!(
            lookup_charge(16, 256, 64, BitBackend::Automatic, tuned),
            (19, 11)
        );
        assert_eq!(
            lookup_charge(16, 256, 64, BitBackend::SimdFrom(32), tuned),
            (1, 1)
        );
        assert_eq!(charge(7, 0), (56, 1));
        assert_eq!(charge(7, 65), (1, 1));
        assert_eq!(charge(7, usize::MAX), (1, 1));
    }

    /// The gate counts the strips as equal: `n` strips are taken exactly if
    /// `W * (n - 1) > h * workers * L1d * n`.
    #[cfg(feature = "parallel")]
    #[test]
    fn gate_counts_the_strips_as_equal() {
        let rows = [
            2, 64, 65, 127, 128, 205, 256, 257, 384, 385, 512, 1000, 2049, 4097,
        ];
        let inner = [1, 2, 8, 64, 80, 333, 1024];
        let cols = [1_usize, 64, 128, 317, 445, 1025, 8192];
        let work = |(m, k, n): (usize, usize, usize), route: M4rmScheduleRoute| {
            let (num, den) = lookup_charge(n.div_ceil(64), 64, k, BitBackend::Automatic, |words| {
                ops::bind_vector_words(Ordinary, words)
            });
            (
                m as u128 * k.div_ceil(route.table_width()) as u128 * num * 64,
                den,
            )
        };
        let shapes: Vec<_> = rows
            .iter()
            .flat_map(|&m| inner.iter().map(move |&k| (m, k)))
            .flat_map(|(m, k)| cols.iter().map(move |&n| (m, k, n)))
            .collect();
        for (l1d, l2, vector_words) in GEOMETRIES {
            let caches = crate::compute::HostCaches { l1d, l2, line: 64 };
            for workers in [1, 2, 3, 4, 6, 12, 24, 64] {
                for (caller, hand_overs) in CALLERS.into_iter().zip([2, 3]) {
                    let (mut split, mut kept_serial) = (0, 0);
                    let context = format!("{workers} workers, {caller:?}, {l1d}");
                    for &shape in &shapes {
                        let (_, k, n) = shape;
                        let route = schedule(Ordinary, k, n.div_ceil(64), vector_words, caches);
                        let select = |caches| {
                            select_row_strips(
                                conservative_m4rm(),
                                Ordinary,
                                shape,
                                route,
                                workers,
                                caller,
                                caches,
                            )
                        };
                        // A hand-over of no bytes leaves the strips that fit.
                        let strips = select(crate::compute::HostCaches { l1d: 0, ..caches });
                        let (work, den) = work(shape, route);
                        let left = work * (strips as u128 - 1);
                        let limit =
                            hand_overs * workers as u128 * l1d as u128 * strips as u128 * den;
                        let expected = if left > limit { strips } else { 1 };
                        assert_eq!(select(caches), expected, "{shape:?}, {context}");
                        split += usize::from(expected > 1);
                        kept_serial += usize::from(expected < strips);
                    }
                    let both_sides = split > 0 && kept_serial > 0;
                    assert_eq!(both_sides, workers > 1, "{context}");
                }
            }
        }

        // 205 rows make strips of 103 and 102. Equal shares are just above the
        // hand-over of a worker, the share of the taller strip is below it.
        // Five words charge one line with both the scalar and AVX2 routes.
        let (shape, geometry) = ((205, 80, 317), GEOMETRIES[0]);
        let selected = CALLERS.map(|caller| {
            strips_on(
                geometry,
                conservative_m4rm(),
                Routes::AUTOMATIC,
                shape,
                2,
                caller,
            )
        });
        assert_eq!(selected, [2, 1]);
        let (l1d, l2, vector_words) = geometry;
        let caches = crate::compute::HostCaches { l1d, l2, line: 64 };
        let (work, den) = work(
            shape,
            schedule(
                Ordinary,
                shape.1,
                shape.2.div_ceil(64),
                vector_words,
                caches,
            ),
        );
        assert_eq!(den, 1);
        assert!(Caller::PoolWorker.split_pays(work, 2, 1, 2, l1d as u128));
        assert!(!Caller::PoolWorker.split_pays(work, 205, 103, 2, l1d as u128));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn handover_comparison_counts_work_beyond_u128() {
        let caller = Caller::OutsidePool;
        assert!(caller.split_pays(u128::MAX, 3, 1, 3, 32 << 10));
        assert!(!caller.split_pays(u128::MAX, 1, 1, 3, 32 << 10));
    }

    /// Among the pools that split a product the strips never decrease, and a
    /// caller outside the pool splits no product that a worker keeps serial.
    #[cfg(feature = "parallel")]
    #[test]
    fn selection_is_consistent_over_shapes_pools_and_callers() {
        use std::num::NonZeroUsize;

        let rows = [
            1, 2, 16, 63, 64, 65, 128, 129, 507, 512, 1000, 1024, 2049, 4096, 10_000,
        ];
        let inner = [1, 2, 8, 63, 64, 65, 333, 1024, 2048, 5000];
        let cols = [1, 64, 65, 128, 256, 1025, 2048, 8192, 40_000];
        let cases = [
            (Routes::AUTOMATIC, M4rmSelectors::default()),
            // Blocks shorter than a strip repeat the table builds within it.
            (route_for(300, false), M4rmSelectors::default()),
            (
                Routes::AUTOMATIC,
                M4rmSelectors::default().with_parallel_min_worker_bytes(NonZeroUsize::new(4096)),
            ),
        ];
        for geometry in GEOMETRIES {
            for (which, (routes, m4rm)) in cases.iter().enumerate() {
                let explicit = m4rm.parallel_min_worker_bytes().is_some();
                let mut turned_serial = 0;
                for shape in rows
                    .iter()
                    .flat_map(|&m| inner.iter().map(move |&k| (m, k)))
                    .flat_map(|(m, k)| cols.iter().map(move |&n| (m, k, n)))
                {
                    let context = format!("{shape:?}, {geometry:?}, selectors {which}");
                    let mut widest = 1;
                    for workers in 1..=64 {
                        let [on_worker, outside] = CALLERS.map(|caller| {
                            strips_on(geometry, m4rm, *routes, shape, workers, caller)
                        });
                        assert!((1..=workers.min(shape.0)).contains(&on_worker), "{context}");
                        assert!(outside == on_worker || outside == 1, "{context}");
                        if on_worker > 1 {
                            assert!(on_worker >= widest, "{context}, {workers} workers");
                            widest = on_worker;
                        } else if widest > 1 {
                            assert!(!explicit, "{context}, {workers} workers");
                            turned_serial += 1;
                        }
                    }
                }
                assert_eq!(
                    turned_serial > 0,
                    !explicit,
                    "{geometry:?}, selectors {which}"
                );
            }
        }
    }

    /// Every strip count partitions the rows and reproduces the serial product.
    #[cfg(feature = "parallel")]
    #[test]
    fn products_match_serial_for_each_strip_count() {
        crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(3), || {
            for (m, k, n) in [(65, 129, 65), (64, 1, 300), (7, 64, 1)] {
                let a = BitMatrix::random_seeded(m, k, 11);
                let b = BitMatrix::random_seeded(k, n, 12);
                let route = m4rm_schedule_route(k, n);
                let serial = multiply(&a, &b);
                for strips in 1..=6 {
                    let visited = std::sync::Mutex::new(Vec::new());
                    let mut out = BitMatrix::zeros(m, n);
                    let stride = out.stride_words();
                    out.for_each_row_strip(strips, |first, words| {
                        visited.lock().unwrap().push((first, words.len() / stride));
                    });
                    let mut visited = visited.into_inner().unwrap();
                    visited.sort_unstable();
                    assert_eq!(visited.len(), strips.min(m));
                    let heights = || visited.iter().map(|&(_, rows)| rows);
                    assert!(heights().max().unwrap() - heights().min().unwrap() <= 1);
                    let end = visited.iter().fold(0, |next, &(first, rows)| {
                        assert_eq!(first, next);
                        first + rows
                    });
                    assert_eq!(end, m);
                    assert_eq!(multiply_groups(Ordinary, &a, &b, route, strips), serial);
                }
            }
        });
    }

    /// Worker-name prefix of the pool whose row strips [`count_strips`] counts.
    #[cfg(feature = "parallel")]
    const COUNTED_THREAD: &str = "m4rm-strip-count";

    /// Row strips entered by workers of the counted pool.
    #[cfg(feature = "parallel")]
    static COUNTED_STRIPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Runs `f` on a pool of `workers` and returns the parallel row strips its
    /// products entered on any of them. Route cells are thread-local, so they
    /// miss a product that a stolen task runs.
    #[cfg(feature = "parallel")]
    pub(crate) fn count_strips(workers: usize, f: impl FnOnce() + Send) -> usize {
        static ONE_POOL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ONE_POOL.lock().unwrap();
        COUNTED_STRIPS.store(0, std::sync::atomic::Ordering::SeqCst);
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .thread_name(|index| format!("{COUNTED_THREAD}-{index}"))
            .build()
            .unwrap()
            .install(f);
        COUNTED_STRIPS.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Worker-name prefix of the pool whose row strips meet at [`strip_rendezvous`].
    #[cfg(feature = "parallel")]
    const PROBE_THREAD: &str = "m4rm-strip-probe";

    /// Distinct pool indices of probe workers that entered a row strip.
    #[cfg(feature = "parallel")]
    static STRIP_PROBE: (
        std::sync::Mutex<std::collections::BTreeSet<usize>>,
        std::sync::Condvar,
    ) = (
        std::sync::Mutex::new(std::collections::BTreeSet::new()),
        std::sync::Condvar::new(),
    );

    /// Holds each row strip on a probe worker until a second worker has
    /// entered one, so an admitted product completes only by spreading its
    /// strips over several pool threads.
    #[cfg(feature = "parallel")]
    pub(super) fn strip_rendezvous() {
        let current = std::thread::current();
        if current
            .name()
            .is_some_and(|name| name.starts_with(COUNTED_THREAD))
        {
            COUNTED_STRIPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        if !current
            .name()
            .is_some_and(|name| name.starts_with(PROBE_THREAD))
        {
            return;
        }
        let (threads, arrived) = &STRIP_PROBE;
        let mut threads = threads.lock().unwrap();
        threads.insert(rayon::current_thread_index().expect("probe strips run on the pool"));
        arrived.notify_all();
        while threads.len() < 2 {
            threads = arrived.wait(threads).unwrap();
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn operator_runs_admitted_product_on_several_pool_threads() {
        let a = BitMatrix::random_seeded(2048, 2048, 653);
        let b = BitMatrix::random_seeded(2048, 2048, 654);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .thread_name(|index| format!("{PROBE_THREAD}-{index}"))
            .build()
            .unwrap();
        let product = pool.install(|| {
            M4RM_ROW_STRIPS.set(None);
            let product = &a * &b;
            assert_eq!(M4RM_ROW_STRIPS.get(), Some(4));
            product
        });
        assert_eq!(product, multiply(&a, &b));
        assert!(STRIP_PROBE.0.lock().unwrap().len() > 1);
    }

    /// The operator and `CpuBackend::matmul` make the same row strips and match
    /// the serial product bit for bit on every pool size.
    #[cfg(feature = "parallel")]
    #[test]
    fn operator_matches_serial_route_under_cpu_backend_selection() {
        use crate::compute::field::run_in_dedicated_parallel_pool;
        use crate::compute::{ComputeBackend, CpuBackend};

        let edges = [0, 1, 63, 64, 65];
        let mut shapes: Vec<_> = edges
            .into_iter()
            .flat_map(|m| {
                edges
                    .into_iter()
                    .flat_map(move |k| edges.into_iter().map(move |n| (m, k, n)))
            })
            .collect();
        shapes.extend([
            (128, 128, 128),
            (512, 512, 512),
            (1024, 1024, 1024),
            (2048, 2048, 2048),
            (4096, 4096, 4096),
            (4096, 1, 4096),
            (1000, 4096, 300),
            (4096, 333, 1025),
            (65, 4096, 4096),
            (3000, 129, 2000),
        ]);
        let cases: Vec<_> = shapes
            .into_iter()
            .enumerate()
            .map(|(seed, (m, k, n))| {
                let a = BitMatrix::random_seeded(m, k, 2 * seed as u64);
                let b = BitMatrix::random_seeded(k, n, 2 * seed as u64 + 1);
                let serial = multiply(&a, &b);
                (a, b, serial)
            })
            .collect();
        for workers in [1, 2, 4] {
            let admitted = run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), || {
                let mut admitted = 0;
                for (a, b, serial) in &cases {
                    let shape = (a.rows(), a.cols(), b.cols());
                    M4RM_ROW_STRIPS.set(None);
                    assert_eq!(&CpuBackend::new().matmul(a, b), serial, "{shape:?}");
                    let backend = M4RM_ROW_STRIPS.replace(None);
                    assert_eq!(&(a * b), serial, "{shape:?}, {workers} workers");
                    let operator = M4RM_ROW_STRIPS.get();
                    assert_eq!(operator, backend, "{shape:?}, {workers} workers");
                    admitted += usize::from(operator > Some(1));
                }
                admitted
            });
            assert_eq!(admitted == 0, workers == 1, "{workers} workers");
        }
    }

    /// Row strips automatic selection gives `shape` on this host.
    #[cfg(feature = "parallel")]
    fn host_strips(shape: (usize, usize, usize), workers: usize, caller: Caller) -> usize {
        let route = m4rm_schedule_route(shape.1, shape.2);
        let caches = crate::tuning::host_caches();
        select_row_strips(
            conservative_m4rm(),
            Ordinary,
            shape,
            route,
            workers,
            caller,
            caches,
        )
    }

    /// `CpuBackend::matmul` makes the strips that
    /// `square_products_select_strips_for_each_pool` states, and a larger pool
    /// keeps a parallel square product parallel.
    #[cfg(feature = "parallel")]
    #[test]
    fn cpu_backend_runs_square_products_on_the_selected_strips() {
        use crate::compute::field::run_in_dedicated_parallel_pool;
        use crate::compute::{ComputeBackend, CpuBackend};

        for order in [1024, 2048, 4096] {
            let a = BitMatrix::random_seeded(order, order, 653);
            let b = BitMatrix::random_seeded(order, order, 654);
            let mut previous = 1;
            for workers in [1, 2, 4, 6, 12] {
                let strips = run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), || {
                    M4RM_ROW_STRIPS.set(None);
                    drop(CpuBackend::new().matmul(&a, &b));
                    M4RM_ROW_STRIPS.get().unwrap()
                });
                let shape = (order, order, order);
                let selected = host_strips(shape, workers, Caller::PoolWorker);
                assert_eq!(strips, selected, "order {order}, {workers} workers");
                assert!(
                    strips > 1 || previous == 1,
                    "order {order}, {workers} workers"
                );
                previous = strips;
            }
        }
    }

    /// One pool, called by one of its workers and from outside. As the rows
    /// grow with the pool, a worker's product splits before the outside caller's.
    #[cfg(feature = "parallel")]
    #[test]
    fn operator_and_cpu_backend_select_by_the_calling_thread() {
        use crate::compute::{ComputeBackend, CpuBackend};

        let run = |a: &BitMatrix, b: &BitMatrix| {
            M4RM_ROW_STRIPS.set(None);
            let backend = CpuBackend::new().matmul(a, b);
            let strips = M4RM_ROW_STRIPS.replace(None).unwrap();
            let product = a * b;
            assert_eq!(M4RM_ROW_STRIPS.get(), Some(strips));
            assert_eq!(product, backend);
            (strips, product)
        };
        let workers = rayon::current_num_threads();
        let mut routes = std::collections::BTreeSet::new();
        for rows in (1..=48).map(|step| step * 8 * workers) {
            let a = BitMatrix::random_seeded(rows, 64, 653);
            let b = BitMatrix::random_seeded(64, 128, 654);
            let serial = multiply(&a, &b);
            assert_eq!(rayon::current_thread_index(), None);
            let (outside, product) = run(&a, &b);
            assert_eq!(product, serial);
            let (on_worker, product) = rayon::scope(|_| run(&a, &b));
            assert_eq!(product, serial);
            for (strips, caller) in [on_worker, outside].into_iter().zip(CALLERS) {
                let selected = host_strips((rows, 64, 128), workers, caller);
                assert_eq!(strips, selected, "{rows} rows, {caller:?}");
            }
            routes.insert((on_worker > 1, outside > 1));
        }
        if workers > 1 {
            let expected = [(false, false), (true, false), (true, true)];
            assert_eq!(routes, expected.into());
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn cpu_backend_matmul_uses_current_pool_and_structural_threshold() {
        use crate::compute::field::run_in_dedicated_parallel_pool;
        use crate::compute::{ComputeBackend, CpuBackend};

        let rhs = BitMatrix::identity(65);
        for (workers, rows, strips) in [(1, 65, 1), (4, 8, 1), (4, 512, 4)] {
            let lhs = BitMatrix::random_seeded(rows, 65, 653);
            run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), || {
                assert_eq!(CpuBackend::new().matmul(&lhs, &rhs), lhs);
                assert_eq!(
                    M4RM_ROW_STRIPS.get(),
                    Some(strips),
                    "{workers} workers, {rows} rows"
                );
            });
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn skinny_parity_precedes_automatic_row_strips() {
        use crate::compute::{ComputeBackend, CpuBackend};

        let (m, k, n) = (1 << 14, 64, 64);
        let m4rm = conservative_m4rm();
        let route = m4rm_schedule_route(k, n);
        let caches = crate::tuning::host_caches();
        assert!(
            select_row_strips(
                m4rm,
                Ordinary,
                (m, k, n),
                route,
                4,
                Caller::PoolWorker,
                caches
            ) > 1
        );
        let a = BitMatrix::random_seeded(m, k, 653);
        let b = BitMatrix::identity(n);
        crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(4), || {
            M4RM_ROW_STRIPS.set(None);
            assert_eq!(CpuBackend::new().matmul(&a, &b), a);
            assert_eq!(M4RM_ROW_STRIPS.get(), Some(1));
            assert_eq!(multiply_parallel_for_test(&a, &b), a);
            assert_eq!(M4RM_ROW_STRIPS.get(), Some(4));
        });
    }

    /// The observed count is the number of strips made, which few rows keep
    /// below the pool size.
    #[cfg(feature = "parallel")]
    #[test]
    fn row_strip_observation_counts_the_strips_made() {
        crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(4), || {
            for inner in [1, 65] {
                let b = BitMatrix::random_seeded(inner, 65, 654);
                for (rows, strips) in [(1, 1), (3, 3), (4, 4), (5, 4), (7, 4), (64, 4)] {
                    let a = BitMatrix::random_seeded(rows, inner, 653);
                    reset_m4rm_effective_schedule_observation();
                    assert_eq!(m4rm_row_strips_observation(), None);
                    let product = multiply_parallel_for_test(&a, &b);
                    assert_eq!(
                        m4rm_row_strips_observation(),
                        Some(strips),
                        "{rows}x{inner}"
                    );
                    assert_eq!(product, multiply(&a, &b));
                    assert_eq!(m4rm_row_strips_observation(), Some(1));
                }
            }
        });
    }

    #[test]
    fn grouped_tables_keep_the_logical_stride_across_vector_boundaries() {
        let a = BitMatrix::identity(65);
        for words in [1, 3, 4, 5, 8, 9] {
            let b = BitMatrix::random_seeded(65, words * 64 - 1, 42);
            assert_eq!(
                multiply_groups(Ordinary, &a, &b, m4rm_schedule_route(a.cols(), b.cols()), 1),
                b
            );
            #[cfg(feature = "parallel")]
            assert_eq!(multiply_parallel_for_test(&a, &b), b);
        }
    }

    #[test]
    fn test_multiply_identity() {
        let a = BitMatrix::identity(4);
        let b = BitMatrix::identity(4);
        let c = multiply(&a, &b);
        for i in 0..4 {
            for j in 0..4 {
                assert_eq!(c.get(i, j), i == j);
            }
        }
    }

    #[test]
    fn test_multiply_simple() {
        let mut a = BitMatrix::zeros(2, 2);
        a.set(0, 0, true);
        a.set(1, 1, true);

        let mut b = BitMatrix::zeros(2, 2);
        b.set(0, 1, true);
        b.set(1, 0, true);

        let c = multiply(&a, &b);

        assert!(c.get(0, 1));
        assert!(c.get(1, 0));
        assert!(!c.get(0, 0));
        assert!(!c.get(1, 1));
    }

    #[test]
    fn test_gray_code_table_correctness() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};

        let mut rng = StdRng::seed_from_u64(42);
        let mut b = BitMatrix::zeros(8, 64);
        for r in 0..8 {
            for c in 0..64 {
                if rng.gen_bool(0.5) {
                    b.set(r, c, true);
                }
            }
        }

        let table = build_gray_table(&b, 0, 8, 64);
        for (idx, entry) in table.iter().enumerate().take(256) {
            let mut expected = vec![0u64; 1];
            for bit in 0..8 {
                if (idx & (1 << bit)) != 0 {
                    let row_words = b.row_words(bit);
                    xor_inplace(&mut expected, row_words);
                }
            }

            assert_eq!(&entry[..], &expected[..], "Table entry {} mismatch", idx);
        }
    }

    #[test]
    fn test_flat_buffer_equivalence() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};

        let mut rng = StdRng::seed_from_u64(123);
        let mut b = BitMatrix::zeros(8, 128);
        for r in 0..8 {
            for c in 0..128 {
                if rng.gen_bool(0.5) {
                    b.set(r, c, true);
                }
            }
        }
        let table_vec = build_gray_table(&b, 0, 8, 128);
        let table_size = 256;
        let stride_words = 128_usize.div_ceil(64);
        let mut table_flat = vec![0u64; table_size * stride_words];
        build_gray_table_flat(&b, 0, 8, &mut table_flat);
        for (idx, vec_entry) in table_vec.iter().enumerate() {
            let entry_start = idx * stride_words;
            let entry_end = entry_start + stride_words;
            let flat_entry = &table_flat[entry_start..entry_end];

            assert_eq!(
                flat_entry,
                &vec_entry[..],
                "Entry {} mismatch between flat and Vec<Vec<>> versions",
                idx
            );
        }
    }

    #[test]
    fn test_multiply_with_flat_buffer() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};

        let mut rng = StdRng::seed_from_u64(456);
        for size in [64, 128, 256] {
            let mut a = BitMatrix::zeros(size, size);
            let mut b = BitMatrix::zeros(size, size);

            for r in 0..size {
                for c in 0..size {
                    if rng.gen_bool(0.5) {
                        a.set(r, c, true);
                    }
                    if rng.gen_bool(0.5) {
                        b.set(r, c, true);
                    }
                }
            }

            let c = multiply(&a, &b);
            assert_eq!(c.rows(), size);
            assert_eq!(c.cols(), size);
            for i in 0..size.min(10) {
                for j in 0..size.min(10) {
                    let mut expected = false;
                    for k in 0..size {
                        if a.get(i, k) && b.get(k, j) {
                            expected = !expected;
                        }
                    }
                    assert_eq!(
                        c.get(i, j),
                        expected,
                        "Mismatch at ({}, {}) for size {}",
                        i,
                        j,
                        size
                    );
                }
            }
        }
    }
}

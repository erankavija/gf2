//! Cached split product tables and the byte-region routes that read them.
//! Each monic reduction polynomial identifies one table set, initialized
//! on first use. The region kernels multiply directly from its nibble tables.

use crate::compute::{HostCaches, L2Geometry};
use crate::field::resources::TablePermit;
use crate::reference::{Choices, Gf256Padding};
use gf2_kernels_simd::gf256_region::{GemmBlock, Gf256RegionFns, SplitTable};
use std::num::NonZeroUsize;
use std::sync::OnceLock;

/// The split table of every constant under one reduction polynomial.
pub(crate) type Gf256SplitTables = [SplitTable; 256];

#[cfg(feature = "test-support")]
std::thread_local! {
    static CLASSICAL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs a GF(2^8) comparison on the current thread with classical GEMM
/// eligibility set to `enabled` for eligible operands.
#[cfg(feature = "test-support")]
pub fn with_gf256_classical_for_test<R>(enabled: bool, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CLASSICAL.set(self.0);
        }
    }
    let _restore = Restore(CLASSICAL.replace(Some(enabled)));
    run()
}

pub(super) fn classical_capability(eligible: bool) -> crate::field::panel_gemm::GemmCapability {
    use crate::field::panel_gemm::GemmCapability;
    let automatic = || crate::gf256_region(false).gemm_strip > 1;
    #[cfg(feature = "test-support")]
    let (enabled, forced) = match CLASSICAL.get() {
        Some(enabled) => (enabled, true),
        None => (automatic(), false),
    };
    #[cfg(not(feature = "test-support"))]
    let (enabled, forced) = (automatic(), false);
    GemmCapability {
        classical: eligible && enabled,
        // The portable table product also serves unscaled overwrites.
        overwrite_transposed: eligible && !enabled && !forced,
        ..GemmCapability::PER_CELL
    }
}

/// Cache blocks of the GF(2^8) byte matrix product: each block reads
/// `depth` rows of the right operand over `width` of its columns, for every
/// row of the left operand, and a right operand given transposed is restored
/// to row order in square tiles of `tile` bytes a side.
///
/// [`Gf256GemmBlocking::structural`] sizes them from the host's caches and
/// the dispatched kernel's strip; [`crate::gf2m::Gf2mField::gf256_gemm_with`]
/// and [`crate::gf2m::Gf2mField::gf256_gemm_transposed_with`] take a
/// caller's blocking instead. Every blocking gives the same product.
///
/// A group of output rows targets at least `depth * width` strip operations.
/// When two groups fit, the current pool shares the rows up to its worker
/// count. Within a parallel base-product batch each product stays serial.
/// Whole-strip rows of the right operand can be copied to an aligned buffer.
/// The stride gains cache lines when the block would fill every way of its
/// L2 sets. [`crate::reference::Gf256Padding`] overrides the padding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gf256GemmBlocking {
    depth: NonZeroUsize,
    width: NonZeroUsize,
    tile: NonZeroUsize,
}

impl Gf256GemmBlocking {
    /// Blocks of `depth` inner indices by `width` columns, and transpose
    /// tiles of `tile` by `tile` bytes.
    #[must_use]
    pub const fn new(depth: NonZeroUsize, width: NonZeroUsize, tile: NonZeroUsize) -> Self {
        Self { depth, width, tile }
    }

    /// The blocking for this host's per-core caches and the dispatched block
    /// kernel.
    ///
    /// One kernel step reads a strip of the block's columns down all `depth`
    /// rows, one cache line per row, and the next strip of the same lines
    /// follows; so `depth` is half the first-level data cache in lines,
    /// leaving the other half to the 8 KiB table set and the left operand's
    /// rows. Every row group of the left operand reads the whole block, so
    /// `width` holds the block to half the second-level cache, rounded down to
    /// whole strips. A transpose tile reads a cache line from each of `tile`
    /// source rows and writes one to each of `tile` destination rows, so
    /// `tile` is one line, shrunk until both sides' lines fit in half the
    /// first-level data cache. On Linux the cache and line sizes are those of CPU 0's
    /// sysfs cache description; elsewhere, or when it is unreadable, 32 KiB,
    /// 256 KiB and 64-byte lines, the per-core sizes of Haswell, the first AVX2
    /// x86-64 core.
    /// With 32 KiB and 512 KiB caches and 64-byte lines, as on a Ryzen 9
    /// 5900X, the blocks are 256 by 1024 and the tiles 64 bytes a side.
    #[must_use]
    pub fn structural() -> Self {
        static STRUCTURAL: OnceLock<Gf256GemmBlocking> = OnceLock::new();
        *STRUCTURAL.get_or_init(|| {
            Self::for_caches(HostCaches::detect(), crate::gf256_region(false).gemm_strip)
        })
    }

    /// The derivation [`Self::structural`] states, for `caches` and a kernel
    /// strip of `strip` columns.
    fn for_caches(caches: HostCaches, strip: usize) -> Self {
        let strip = strip.max(1);
        let depth = (caches.l1d / (2 * caches.line.max(1))).max(1);
        let width = (caches.l2 / (2 * depth) / strip * strip).max(strip);
        let line = caches.line.max(1);
        let tile = line.min(caches.l1d / (4 * line)).max(1);
        Self::new(
            NonZeroUsize::new(depth).expect("a positive depth"),
            NonZeroUsize::new(width).expect("a positive width"),
            NonZeroUsize::new(tile).expect("a positive tile"),
        )
    }

    /// Returns the inner indices of one block.
    #[must_use]
    pub const fn depth(self) -> usize {
        self.depth.get()
    }

    /// Returns the columns of one block.
    #[must_use]
    pub const fn width(self) -> usize {
        self.width.get()
    }

    /// Returns the side of one transpose tile in bytes.
    #[must_use]
    pub const fn tile(self) -> usize {
        self.tile.get()
    }
}

/// XORs `table`'s products of the sources of `x` into the destinations of
/// `y`, of the same length, in one pass.
///
/// `source_byte` reads the GF(2^8) value out of a source element and
/// `accumulate` XORs one product into a destination element, so the same
/// route serves the runtime-context element and the compile-time-configured
/// wide value. Elements of 8 or 16 bytes leave nothing for the byte kernel to
/// gain over one pass: copying the values into bytes and back costs more than
/// the products. From 256 entries on, the route expands the constant's split
/// table into its 256 products once and looks each one up; a shorter slice
/// reads the split table directly. Allocates nothing.
pub(crate) fn axpy_elements<Y, X>(
    y: &mut [Y],
    x: &[X],
    table: &SplitTable,
    source_byte: impl Fn(&X) -> u8,
    accumulate: impl Fn(&mut Y, u8),
) {
    debug_assert_eq!(y.len(), x.len());
    // A row costs one split lookup per byte value, more than a shorter slice.
    if x.len() < 256 {
        for (destination, source) in y.iter_mut().zip(x) {
            accumulate(destination, table.apply(source_byte(source)));
        }
        return;
    }
    let row: [u8; 256] = core::array::from_fn(|value| table.apply(value as u8));
    for (destination, source) in y.iter_mut().zip(x) {
        accumulate(destination, row[usize::from(source_byte(source))]);
    }
}

/// Shape of one dense product: an `m × k` left operand by a `k × n` right
/// operand.
pub(crate) struct GemmShape {
    /// Rows of the left operand and of the output.
    pub(crate) m: usize,
    /// Inner dimension summed over.
    pub(crate) k: usize,
    /// Columns of the right operand and of the output.
    pub(crate) n: usize,
}

fn right_stride(
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    l2: L2Geometry,
    strip: usize,
    requested: Option<NonZeroUsize>,
) -> usize {
    let L2Geometry { line, sets, ways } = l2;
    let n = shape.n;
    // Consecutive lines within one set span cannot conflict.
    if requested.is_none() && shape.k.saturating_mul(n) < line * sets {
        return n;
    }
    if !n.is_multiple_of(strip) || !line.is_multiple_of(strip) {
        return n;
    }

    let padded = |lines: usize| {
        let mut stride = n.checked_add(lines.checked_mul(line)?)?;
        // A fully associative cache has no second set to shift into.
        if sets > 1 && stride.is_multiple_of(line) && (stride / line).is_multiple_of(sets) {
            stride = stride.checked_add(line)?;
        }
        let bytes = shape.k.checked_mul(stride)?.checked_add(line - 1)?;
        (bytes <= isize::MAX as usize).then_some(stride)
    };
    if let Some(stride) = requested
        .map(NonZeroUsize::get)
        .filter(|&lines| lines <= sets && blocking.width().is_multiple_of(strip))
        .and_then(padded)
    {
        return stride;
    }
    if sets == 1 || !n.is_multiple_of(line) {
        return n;
    }
    let gcd = crate::gcd_u64(sets as u64, (n / line) as u64) as usize;
    let depth = blocking.depth().min(shape.k);
    let width = blocking.width().min(n).div_ceil(line);
    // Row starts cycle through sets/gcd positions, each gcd sets apart.
    let period = sets / gcd;
    let available = (period * width.min(gcd)).saturating_mul(ways);
    if period > 1 && depth.saturating_mul(width) < available {
        return n;
    }
    // With power-of-two blocking this spreads one block over the sets.
    padded((sets / depth).clamp(1, sets - 1)).unwrap_or(n)
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
fn row_grain(
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    strip: usize,
    requested: Option<NonZeroUsize>,
) -> usize {
    let m = shape.m;
    let groups = if let Some(rows) = requested {
        m.div_ceil(rows.get())
    } else {
        let block = blocking.depth().saturating_mul(blocking.width());
        let chunks = shape.k.saturating_mul(shape.n.div_ceil(strip));
        if (m / 2).saturating_mul(chunks) < block {
            return m;
        }
        m / block.div_ceil(chunks)
    };
    // Small products need not initialize Rayon's global pool.
    if groups < 2 || crate::field::panel_gemm::in_parallel_base_batch() {
        return m;
    }
    let workers = rayon::current_num_threads();
    if workers == 1 {
        return m;
    }
    requested.map_or_else(|| m.div_ceil(groups.min(workers)), NonZeroUsize::get)
}

/// `c = a · b` over bytes, `a` `m × k`, `b` `k × n` and `c` `m × n`, all
/// row-major, overwriting `c`.
///
/// The product runs in the blocks of `blocking`, each through the block
/// kernel `crate::gf256_region(scalar_only)` selects, so a block of the right
/// operand is read from cache by every row of the left one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_bytes(
    choice: impl Choices,
    tables: &Gf256SplitTables,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b: &[u8],
    c: &mut [u8],
    scalar_only: bool,
) {
    gemm_bytes_aligning(choice, tables, shape, blocking, a, b, c, scalar_only, None);
}

/// Packing and multiplication share the resolved stride and kernel.
pub(super) struct GemmPlan {
    pub(super) stride: usize,
    pub(super) alignment: usize,
    region: &'static Gf256RegionFns,
    grain: usize,
}

impl GemmPlan {
    pub(super) fn new(
        choice: impl Choices,
        shape: &GemmShape,
        blocking: Gf256GemmBlocking,
        scalar_only: bool,
    ) -> Self {
        let region = crate::gf256_region(scalar_only);
        let strip = region.gemm_strip;
        if shape.k == 0 || shape.n == 0 {
            return Self {
                stride: shape.n,
                alignment: strip,
                region,
                grain: shape.m,
            };
        }
        let l2 = HostCaches::l2_geometry();
        let padding = |lines| right_stride(shape, blocking, l2, strip, lines);
        let stride = match choice.routes().gf256_padding {
            Gf256Padding::Automatic => padding(None),
            Gf256Padding::Unpadded => shape.n,
            Gf256Padding::Lines(lines) => padding(Some(lines)),
        };
        #[cfg(test)]
        crate::field::matrix::record_gemm_observation(|o| o.right_stride = Some(stride));
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        let grain = row_grain(
            shape,
            blocking,
            strip,
            crate::field::matrix::forced_gemm_task_rows(),
        );
        #[cfg(any(not(feature = "parallel"), verify_lean))]
        let grain = shape.m;
        Self {
            stride,
            alignment: if stride == shape.n { strip } else { l2.line },
            region,
            grain,
        }
    }

    fn buffer<'a>(&self, storage: &'a mut Vec<u8>, k: usize) -> &'a mut [u8] {
        let len = k * self.stride;
        let required = len + (self.alignment - 1);
        if storage.len() < required {
            storage.resize(required, 0);
        }
        aligned_bytes(storage, len, self.alignment)
    }
}

/// A lent buffer holds the aligned or padded copy when needed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_bytes_aligning(
    choice: impl Choices,
    tables: &Gf256SplitTables,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b: &[u8],
    c: &mut [u8],
    scalar_only: bool,
    aligned: Option<&mut Vec<u8>>,
) {
    let GemmShape { m, k, n } = *shape;
    debug_assert_eq!((a.len(), b.len(), c.len()), (m * k, k * n, m * n));
    // An empty operand has no block to address past its first.
    if m == 0 || k == 0 || n == 0 {
        c.fill(0);
        return;
    }
    let layout = GemmPlan::new(choice, shape, blocking, scalar_only);
    let strip = layout.region.gemm_strip;
    let mut own = Vec::new();
    let b = if layout.stride != n
        || (n.is_multiple_of(strip)
            && blocking.width().is_multiple_of(strip)
            && b.as_ptr().align_offset(strip) != 0
            && b.len() <= isize::MAX as usize - (strip - 1))
    {
        let dest = layout.buffer(aligned.unwrap_or(&mut own), k);
        if layout.stride == n {
            dest.copy_from_slice(b);
        } else {
            for (src, dst) in b.chunks_exact(n).zip(dest.chunks_exact_mut(layout.stride)) {
                dst[..n].copy_from_slice(src);
            }
        }
        &*dest
    } else {
        b
    };
    gemm_packed(tables, shape, blocking, a, b, c, layout);
}

/// The right operand contains exactly `k` complete rows including their padding.
pub(super) fn gemm_packed(
    tables: &Gf256SplitTables,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b: &[u8],
    c: &mut [u8],
    plan: GemmPlan,
) {
    let GemmShape { m, k, n } = *shape;
    c.fill(0);
    if m == 0 || n == 0 || k == 0 {
        return;
    }
    debug_assert!(plan.stride >= n && plan.stride * k == b.len());
    let whole = GemmBlock {
        tables,
        a,
        a_stride: k,
        b,
        b_stride: plan.stride,
        rows: m,
        depth: k,
        width: n,
    };
    if plan.grain == m && k <= blocking.depth() && n <= blocking.width() {
        (plan.region.gemm_block_fn)(&whole, c, n);
    } else {
        gemm_blocked(&whole, c, blocking, &plan);
    }
    #[cfg(any(test, feature = "test-support"))]
    LAST_GF256_GEMM_ROUTE.set(Some(
        if plan.region.gemm_strip > 1 && n.min(blocking.width()) >= plan.region.gemm_strip {
            Gf256GemmRoute::Vector
        } else {
            Gf256GemmRoute::Scalar
        },
    ));
}

fn gemm_blocked(whole: &GemmBlock<'_>, c: &mut [u8], blocking: Gf256GemmBlocking, plan: &GemmPlan) {
    let (k, n) = (whole.depth, whole.width);
    let kernel = plan.region.gemm_block_fn;
    let multiply = |start: usize, output: &mut [u8]| {
        let rows = output.len() / n;
        for depth_start in (0..k).step_by(blocking.depth()) {
            let depth = blocking.depth().min(k - depth_start);
            for column in (0..n).step_by(blocking.width()) {
                let width = blocking.width().min(n - column);
                let block = GemmBlock {
                    a: &whole.a[start * k + depth_start..],
                    b: &whole.b[depth_start * whole.b_stride + column..],
                    rows,
                    depth,
                    width,
                    ..*whole
                };
                kernel(&block, &mut output[column..], n);
            }
        }
    };
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    if plan.grain < whole.rows {
        use rayon::prelude::*;
        crate::field::matrix::exclude_pool_waits(|| {
            c.par_chunks_mut(plan.grain * n)
                .enumerate()
                .for_each(|(i, rows)| multiply(i * plan.grain, rows));
        });
        return;
    }
    multiply(0, c);
}

fn aligned_bytes(storage: &mut [u8], len: usize, strip: usize) -> &mut [u8] {
    let offset = storage.as_ptr().align_offset(strip);
    &mut storage[offset..offset + len]
}

/// Writes the logical product through one full byte strip. The caller
/// supplies a vector strip wider than the nonempty logical rows.
/// Returns `false` with `out` intact if padded sizes cannot be represented.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_region_padded<T>(
    choice: impl Choices,
    a: &[T],
    b: &[T],
    shape: &GemmShape,
    out: &mut [T],
    tables: &Gf256SplitTables,
    strip: usize,
    byte_of: impl Fn(&T) -> u8,
    store: impl Fn(&mut T, u8),
) -> bool {
    let GemmShape { m, k, n } = *shape;
    debug_assert!(n > 0 && n < strip);
    debug_assert_eq!((a.len(), b.len(), out.len()), (m * k, k * n, m * n));
    let Some(right_storage_len) = k
        .checked_mul(strip)
        .and_then(|len| len.checked_add(strip - 1))
        .filter(|&len| len <= isize::MAX as usize)
    else {
        return false;
    };
    let Some(products_len) = m
        .checked_mul(strip)
        .filter(|&len| len <= isize::MAX as usize)
    else {
        return false;
    };

    let left: Vec<u8> = a.iter().map(&byte_of).collect();
    let mut right_storage = vec![0u8; right_storage_len];
    let right = aligned_bytes(&mut right_storage, k * strip, strip);
    for (src, dst) in b.chunks_exact(n).zip(right.chunks_exact_mut(strip)) {
        for (value, slot) in src.iter().zip(dst) {
            *slot = byte_of(value);
        }
    }

    let mut products = vec![0u8; products_len];
    gemm_bytes(
        choice,
        tables,
        &GemmShape { m, k, n: strip },
        Gf256GemmBlocking::structural(),
        &left,
        right,
        &mut products,
        false,
    );
    for (src, dst) in products.chunks_exact(strip).zip(out.chunks_exact_mut(n)) {
        for (&product, slot) in src.iter().zip(dst) {
            store(slot, product);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    LAST_GF256_GEMM_ROUTE.set(Some(Gf256GemmRoute::PaddedVector));
    true
}

#[cfg(not(verify_lean))]
pub(super) use super::elimination::lent_bytes;

/// The Lean extraction has no workspace to lend.
#[cfg(verify_lean)]
pub(super) fn lent_bytes<F>(
    _lent: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> Option<&mut [Vec<u8>; 3]> {
    None
}

/// Restores the transposed right operand directly into its padded layout.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_transposed_bytes(
    choice: impl Choices,
    tables: &Gf256SplitTables,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b_t: &[u8],
    c: &mut [u8],
    scalar_only: bool,
    right: Option<&mut Vec<u8>>,
) {
    let mut own = Vec::new();
    let (b, plan) = restore_aligned(
        choice,
        right.unwrap_or(&mut own),
        b_t,
        shape,
        blocking,
        scalar_only,
        |byte| *byte,
    );
    gemm_packed(tables, shape, blocking, a, b, c, plan);
}

fn restore_aligned<'s, T>(
    choice: impl Choices,
    storage: &'s mut Vec<u8>,
    b_t: &[T],
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    scalar_only: bool,
    byte_of: impl Fn(&T) -> u8,
) -> (&'s [u8], GemmPlan) {
    let GemmShape { k, n, .. } = *shape;
    let layout = GemmPlan::new(choice, shape, blocking, scalar_only);
    let right = layout.buffer(storage, k);
    crate::matrix_like::pack_transposed_bytes_strided(
        b_t,
        (n, k),
        right,
        layout.stride,
        blocking.tile(),
        byte_of,
    );
    (right, layout)
}

/// Writes the product of `a` and the operand `b_t` holds transposed into
/// `out`, through [`gemm_packed`].
///
/// `b_t` is the right operand in `n × k` row-major order, the form the
/// whole-product hook receives; restoring it to `k × n` lets the block kernel
/// read rows of the right operand, and costs `O(kn)` byte moves inside an
/// `O(mkn)` product. `byte_of` reads the GF(2^8) value out of an operand
/// element and `store` writes one result byte into a destination element, so
/// the same traversal serves the runtime-context element and the
/// compile-time-configured wide value.
///
/// # Arguments
///
/// * `a` — left operand, `m × k` row-major, `m * k` elements.
/// * `b_t` — transposed right operand, `n × k` row-major, `n * k` elements.
/// * `out` — destination, `m × n` row-major, overwritten rather than
///   accumulated into.
///
/// # Complexity
///
/// `O(mkn)` table lookups over three byte buffers holding `mk + kn + mn`
/// bytes plus alignment and row padding. The caller can lend buffers for the left operand,
/// restored right operand and products. Otherwise the call allocates
/// exactly those three.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_region<T>(
    choice: impl Choices,
    a: &[T],
    b_t: &[T],
    shape: &GemmShape,
    out: &mut [T],
    tables: &Gf256SplitTables,
    blocking: Gf256GemmBlocking,
    byte_of: impl Fn(&T) -> u8,
    store: impl Fn(&mut T, u8),
    lent: Option<&mut [Vec<u8>; 3]>,
) {
    let GemmShape { m, k, n } = *shape;
    debug_assert_eq!(a.len(), m * k);
    debug_assert_eq!(b_t.len(), n * k);
    debug_assert_eq!(out.len(), m * n);
    if m == 0 || n == 0 {
        return;
    }

    let mut own = Default::default();
    let [left, right, products] = lent.unwrap_or(&mut own);
    left.clear();
    left.extend(a.iter().map(&byte_of));
    let (right, plan) = restore_aligned(choice, right, b_t, shape, blocking, false, byte_of);
    // `gemm_packed` zeroes the products itself.
    if products.len() < m * n {
        products.resize(m * n, 0);
    }
    let products = &mut products[..m * n];
    gemm_packed(tables, shape, blocking, left, right, products, plan);
    for (slot, &product) in out.iter_mut().zip(products.iter()) {
        store(slot, product);
    }
}

/// The outcome of one GF(2^8) table dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gf256TableLane {
    /// The byte-region kernels over the cached split tables.
    SplitTable,
    /// The dispatch declined, leaving the caller on the route it takes
    /// without the table.
    Declined,
}

/// Selects between the cached-table lane and the consumer's own scalar path
/// for one GF(2^8) operation.
///
/// # Dispatch predicate
///
/// This is the authoritative statement of when the table lane runs; every
/// other mention of this dispatch cites it by name rather than restate it.
///
/// The table lane runs when *all* of the following hold:
///
/// 1. `degree` is 8, so every field value is one byte.
/// 2. `single_u64_word` — the representation holds that value in a single
///    `u64`-backed word, which is `V::IS_U64` for the runtime-context element
///    and `N == 1` for the wide value.
/// 3. `shared_field_context` returns `true`. The runtime-context element
///    passes a comparison of the operands' field handles, which leaves
///    operands of several fields or policies to the scalar path and its
///    field-context assertion; the compile-time-configured wide value
///    carries its field in its type and passes a constant `true`. It is
///    evaluated only after the two cheap guards above pass, so a declined
///    call pays nothing for it.
/// 4. The field permits tables. Forced scalar dispatch and
///    [`Prohibit`](crate::field::resources::Prohibit) exclude them on all carriers.
///
/// Table eligibility is independent of SIMD. The byte product dispatches its
/// blocks to the host vector kernel or the portable scalar kernel. Other
/// degrees or backing widths, multi-word values, mixed field contexts and
/// disabled tables leave the consumer on its ordinary path.
///
/// Either lane records itself through the witness
/// [`last_gf256_table_lane`] reads.
pub(crate) fn gf256_table_dispatch(
    degree: usize,
    single_u64_word: bool,
    reduction_low: u8,
    permit: Option<TablePermit>,
    shared_field_context: impl FnOnce() -> bool,
) -> Option<&'static Gf256SplitTables> {
    if let Some(permit) =
        permit.filter(|_| degree == 8 && single_u64_word && shared_field_context())
    {
        record_gf256_table_lane(Gf256TableLane::SplitTable);
        Some(permit.byte_products(degree, reduction_low))
    } else {
        record_gf256_table_lane(Gf256TableLane::Declined);
        None
    }
}

/// Records the lane the most recent GF(2^8) table dispatch selected.
///
/// Compiled away outside `test` and `test-support` builds, where the recorder
/// is an empty inlined function.
#[cfg(any(test, feature = "test-support"))]
#[inline]
fn record_gf256_table_lane(lane: Gf256TableLane) {
    LAST_GF256_TABLE_LANE.with(|cell| cell.set(Some(lane)));
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn record_gf256_table_lane(_lane: Gf256TableLane) {}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Lane of the most recent GF(2^8) table dispatch on this thread.
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_GF256_TABLE_LANE: std::cell::Cell<Option<Gf256TableLane>> =
        const { std::cell::Cell::new(None) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_GF256_GEMM_ROUTE: std::cell::Cell<Option<Gf256GemmRoute>> =
        const { std::cell::Cell::new(None) };
}

/// The route of a completed nonempty GF(2^8) product.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gf256GemmRoute {
    /// All columns ran on the portable kernel or the scalar tail.
    Scalar,
    /// One or more full vector strips ran on the logical columns.
    Vector,
    /// The row-major hook packed each short row into one vector strip.
    PaddedVector,
    /// A square product over bit planes with three Karatsuba levels.
    Karatsuba,
}

/// Reads and clears this thread's last completed nonempty GF(2^8) byte product route.
#[cfg(any(test, feature = "test-support"))]
pub fn take_last_gf256_gemm_route() -> Option<Gf256GemmRoute> {
    LAST_GF256_GEMM_ROUTE.replace(None)
}

/// Byte width of the dispatched GF(2^8) GEMM kernel's strip, the alignment of
/// the copy the product makes of a misaligned right operand.
#[cfg(any(test, feature = "test-support"))]
pub fn gf256_gemm_strip() -> usize {
    crate::gf256_region(false).gemm_strip
}

/// The lane the most recent GF(2^8) table dispatch took on this thread.
///
/// The witness the conformance suite reads to prove which path a public call
/// took. A thread that has dispatched nothing yet reports
/// [`Gf256TableLane::Declined`].
#[cfg(any(test, feature = "test-support"))]
pub fn last_gf256_table_lane() -> Gf256TableLane {
    LAST_GF256_TABLE_LANE
        .with(std::cell::Cell::get)
        .unwrap_or(Gf256TableLane::Declined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::resources::{Resolution, ResourcePolicy};
    use crate::gf2m::Gf2mField;

    fn permit(enabled: bool) -> Option<TablePermit> {
        Resolution::of(ResourcePolicy::Ordinary).admit(enabled)
    }

    fn split_tables(key: u8) -> &'static Gf256SplitTables {
        permit(true).unwrap().byte_products(8, key)
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    mod installed_rows {
        use super::*;
        use crate::compute::field::run_in_dedicated_parallel_pool;
        use crate::core_tuning as support;
        use crate::field::matrix::force_gemm_task_rows;

        support::fresh_tuning_test!(shared_gemm_grain_partitions_both_kernels, {
            force_gemm_task_rows(NonZeroUsize::new(7));
            let shape = GemmShape { m: 19, k: 3, n: 5 };
            let plan = || {
                GemmPlan::new(
                    crate::reference::Ordinary,
                    &shape,
                    Gf256GemmBlocking::structural(),
                    false,
                )
            };
            run_in_dedicated_parallel_pool(NonZeroUsize::new(1), || {
                assert_eq!(plan().grain, shape.m)
            });
            run_in_dedicated_parallel_pool(NonZeroUsize::new(3), || {
                assert_eq!(plan().grain, 7);
                #[cfg(feature = "simd")]
                if gf2_kernels_simd::mersenne::detect().is_some() {
                    use crate::field::resources::{Ordinary, Prohibit};
                    use crate::gfp::{simd_ops::m31_rows_fill_pool, Fp};
                    // Seven rows give a third task only after the fourteenth row.
                    fn fills<B: crate::field::FiniteField>(m: usize) -> bool {
                        let active = crate::tuning::active();
                        m31_rows_fill_pool::<B>(
                            crate::reference::Routes::AUTOMATIC,
                            active.gemm(),
                            (m, 3, 5),
                            3,
                        )
                    }
                    type M31<M = Ordinary> = Fp<2147483647, M>;
                    assert!(!fills::<M31>(14));
                    assert!(fills::<M31>(15));
                    assert!(!fills::<M31<Prohibit>>(14));
                    assert!(fills::<M31<Prohibit>>(15));
                    // A degree-one quotient has no Mersenne31 row kernel.
                    struct Linear;
                    impl crate::gfpn::ConstQuotientConfig<1> for Linear {
                        type BaseField = M31;
                        const MODULUS: [M31; 1] = [M31::new(1)];
                    }
                    assert!(!fills::<crate::gfpn::ConstQuotient<1, Linear>>(15));
                }
                crate::field::panel_gemm::with_base_batch(false, 2, || {
                    assert_eq!(plan().grain, shape.m);
                });
            });
        });
    }

    /// Independent schoolbook oracle: the carry-less product of two bytes,
    /// reduced by the degree-8 modulus bit by bit.
    ///
    /// Shares no code with the table builder's doubling recurrence
    /// and names no arithmetic from this crate.
    fn schoolbook_product(c: u8, v: u8, reduction_low: u8) -> u8 {
        let mut product: u16 = 0;
        for bit in 0..8 {
            if (v >> bit) & 1 == 1 {
                product ^= u16::from(c) << bit;
            }
        }
        let modulus: u16 = 0x100 | u16::from(reduction_low);
        for degree in (8..16).rev() {
            if product & (1u16 << degree) != 0 {
                product ^= modulus << (degree - 8);
            }
        }
        product as u8
    }

    /// The low eight bits of every irreducible degree-8 modulus, taken from
    /// the crate's own Rabin irreducibility test rather than a copied list.
    fn irreducible_keys() -> Vec<u8> {
        (0u16..256)
            .filter(|low| Gf2mField::new(8, 0x100 | u64::from(*low)).is_irreducible_rabin())
            .map(|low| low as u8)
            .collect()
    }

    #[test]
    fn the_crate_reports_thirty_irreducible_degree_8_moduli() {
        // Monic irreducible polynomials of degree 8 over GF(2): Mobius inversion
        // of 2^n = sum over d | n of d * N(d) gives (2^8 - 2^4) / 8.
        let expected = (256 - 16) / 8;
        assert_eq!(irreducible_keys().len(), expected);
    }

    #[test]
    fn every_entry_of_every_irreducible_modulus_matches_the_schoolbook_oracle() {
        for key in irreducible_keys() {
            let tables = split_tables(key);
            for c in 0..=255u8 {
                for v in 0..=255u8 {
                    assert_eq!(
                        tables[usize::from(c)].apply(v),
                        schoolbook_product(c, v, key),
                        "product {c} * {v} under the modulus with low bits {key:#04x}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_zero_coefficient_gives_an_all_zero_row_and_one_gives_the_identity() {
        for key in irreducible_keys() {
            let tables = split_tables(key);
            for v in 0..=255u8 {
                assert_eq!(tables[0].apply(v), 0);
                assert_eq!(tables[1].apply(v), v);
            }
        }
    }

    #[test]
    fn a_second_lookup_of_a_key_returns_the_same_table() {
        let key = crate::gf2m::POLY_11D as u8;
        let first = split_tables(key);
        let second = split_tables(key);
        assert!(std::ptr::eq(first, second));

        let other = split_tables(crate::gf2m::POLY_11B as u8);
        assert!(!std::ptr::eq(first, other));
    }

    #[test]
    fn concurrent_first_touches_of_one_key_observe_one_table() {
        // A key no other test in this module touches, so the threads below
        // race on its construction.
        let key = 0x2b;
        let observed: Vec<&'static Gf256SplitTables> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| scope.spawn(move || split_tables(key)))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("a table lookup does not panic"))
                .collect()
        });

        let first = observed[0];
        assert!(observed.iter().all(|table| std::ptr::eq(*table, first)));
        for c in 0..=255u8 {
            for v in 0..=255u8 {
                assert_eq!(
                    first[usize::from(c)].apply(v),
                    schoolbook_product(c, v, key)
                );
            }
        }
    }

    #[test]
    fn the_blocked_product_matches_the_schoolbook_sum_across_block_edges() {
        let key = crate::gf2m::POLY_11D as u8;
        let mut rng = crate::rng::Lcg::new(0x9e37_79b9);
        let mut next = || (rng.next_u64() >> 56) as u8;
        let blocking = |depth, width| {
            Gf256GemmBlocking::new(
                NonZeroUsize::new(depth).unwrap(),
                NonZeroUsize::new(width).unwrap(),
                NonZeroUsize::new(1).unwrap(),
            )
        };
        let structural = Gf256GemmBlocking::structural();
        let (depth, width) = (structural.depth(), structural.width());
        for (blocking, (m, k, n)) in [
            (structural, (0, 3, 4)),
            (structural, (3, 0, 4)),
            (structural, (1, 1, 1)),
            (structural, (5, depth + 3, 7)),
            (structural, (6, 9, width + 33)),
            (structural, (9, depth + 1, width + 1)),
            (blocking(1, 1), (5, 7, 9)),
            (blocking(3, 33), (6, 10, 100)),
            (blocking(7, 32), (4, 15, 65)),
            (blocking(64, 31), (9, 130, 95)),
        ] {
            let a: Vec<u8> = (0..m * k).map(|_| next()).collect();
            let b: Vec<u8> = (0..k * n).map(|_| next()).collect();
            let mut c = vec![0xa5u8; m * n];
            gemm_bytes(
                crate::reference::Ordinary,
                split_tables(key),
                &GemmShape { m, k, n },
                blocking,
                &a,
                &b,
                &mut c,
                false,
            );
            for i in 0..m {
                for j in 0..n {
                    let expected = (0..k).fold(0, |sum, p| {
                        sum ^ schoolbook_product(a[i * k + p], b[p * n + j], key)
                    });
                    assert_eq!(
                        c[i * n + j],
                        expected,
                        "{m}x{k}x{n} at {i},{j} under {blocking:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn right_rows_leave_ways_free_for_the_other_operands() {
        let caches = HostCaches {
            l1d: 32 << 10,
            l2: 512 << 10,
            line: 64,
        };
        let blocking = Gf256GemmBlocking::for_caches(caches, 32);
        let (line, sets, ways) = (64, 1024, 8);
        for n in [1024, 2048, 4096, 8192, 65536] {
            let shape = GemmShape {
                m: 4096,
                k: 4096,
                n,
            };
            let stride = right_stride(&shape, blocking, L2Geometry { line, sets, ways }, 32, None);
            assert!(stride >= n && stride.is_multiple_of(line));
            let mut occupancy = vec![0; sets];
            for i in 0..blocking.depth() {
                for j in 0..blocking.width() / line {
                    occupancy[(i * (stride / line) + j) % sets] += 1;
                }
            }
            assert!(!stride.is_multiple_of(line * sets));
            assert!(occupancy.into_iter().max().unwrap() < ways, "order {n}");
        }
    }

    #[test]
    fn padding_respects_alignment_overrides_and_storage_bounds() {
        let l2 = L2Geometry {
            line: 64,
            sets: 16,
            ways: 4,
        };
        let blocking = Gf256GemmBlocking::new(
            NonZeroUsize::new(16).unwrap(),
            NonZeroUsize::new(256).unwrap(),
            NonZeroUsize::MIN,
        );
        let shape = GemmShape {
            m: 1,
            k: 16,
            n: 15 * l2.line,
        };
        let stride = |n, lines| {
            right_stride(
                &GemmShape { n, ..shape },
                blocking,
                l2,
                32,
                NonZeroUsize::new(lines),
            )
        };
        // A one-line shift would put every row in the same set.
        assert_eq!(stride(shape.n, 0), shape.n + 2 * l2.line);
        assert_eq!(stride(shape.n, 1), shape.n + 2 * l2.line);
        assert_eq!(stride(shape.n, usize::MAX), stride(shape.n, 0));
        assert_eq!(stride(96, 3), 96 + 3 * l2.line);
        assert_eq!(stride(65, 3), 65);
        assert_eq!(stride(96, l2.sets + 1), 96);
        // A right operand shorter than a set span still honors an override.
        let short = GemmShape {
            k: l2.sets - 1,
            n: l2.line,
            ..shape
        };
        let direct = L2Geometry { ways: 1, ..l2 };
        assert_eq!(right_stride(&short, blocking, direct, 32, None), short.n);
        assert_eq!(
            right_stride(&short, blocking, direct, 32, Some(NonZeroUsize::MIN)),
            short.n + l2.line
        );
        assert!(
            right_stride(
                &GemmShape {
                    k: l2.sets,
                    ..short
                },
                blocking,
                direct,
                32,
                None
            ) > short.n
        );
        let one_set = L2Geometry { sets: 1, ..l2 };
        assert_eq!(right_stride(&shape, blocking, one_set, 32, None), shape.n);
        let huge = (isize::MAX as usize / shape.k) & !31;
        assert_eq!(stride(huge, 3), huge);
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn row_partition_respects_the_enclosing_batch_and_pool() {
        use crate::compute::field::run_in_dedicated_parallel_pool;
        use crate::field::panel_gemm::{with_base_batch, with_retained_workspace};
        let caches = HostCaches {
            l1d: 32 << 10,
            l2: 512 << 10,
            line: 64,
        };
        let blocking = Gf256GemmBlocking::for_caches(caches, 32);
        let large = GemmShape {
            m: 4096,
            k: 4096,
            n: 4096,
        };
        let tiny = GemmShape {
            m: 65,
            k: 63,
            n: 64,
        };
        let forced = || row_grain(&tiny, blocking, 32, NonZeroUsize::new(7));
        run_in_dedicated_parallel_pool(NonZeroUsize::new(1), || {
            assert_eq!(forced(), tiny.m);
            assert_eq!(row_grain(&large, blocking, 32, None), large.m);
        });
        run_in_dedicated_parallel_pool(NonZeroUsize::new(3), || {
            let rows = row_grain(&large, blocking, 32, None);
            assert_eq!(large.m.div_ceil(rows), 3);
            assert_eq!(row_grain(&tiny, blocking, 32, None), tiny.m);
            let first = 2 * (blocking.depth() * blocking.width()).div_ceil(tiny.k * 2);
            let rows = |m| row_grain(&GemmShape { m, ..tiny }, blocking, 32, None);
            assert_eq!(rows(first - 1), first - 1);
            assert_eq!(rows(first), first / 2);
            assert_eq!(
                row_grain(&tiny, blocking, 32, Some(NonZeroUsize::MAX)),
                tiny.m
            );
            for multi_wave in [false, true] {
                with_base_batch(multi_wave, 1, || {
                    assert_eq!(forced(), tiny.m);
                    assert_eq!(row_grain(&large, blocking, 32, None), large.m);
                });
            }
            assert_eq!(with_retained_workspace(0, |_| forced()), 7);
        });
    }

    #[test]
    fn the_structural_blocking_follows_the_caches_and_the_strip() {
        let caches = |l1d: usize, l2: usize, line: usize| HostCaches { l1d, l2, line };
        for (caches, strip, (depth, width, tile)) in [
            (caches(32 << 10, 512 << 10, 64), 32, (256, 1024, 64)),
            (caches(32 << 10, 256 << 10, 64), 32, (256, 512, 64)),
            (caches(48 << 10, 2 << 20, 64), 32, (384, 2720, 64)),
            (caches(48 << 10, 2 << 20, 64), 1, (384, 2730, 64)),
            (caches(16 << 10, 256 << 10, 128), 32, (64, 2048, 32)),
            (caches(64, 64, 64), 32, (1, 32, 1)),
            (caches(0, 0, 0), 0, (1, 1, 1)),
        ] {
            let blocking = Gf256GemmBlocking::for_caches(caches, strip);
            assert_eq!(
                (blocking.depth(), blocking.width(), blocking.tile()),
                (depth, width, tile),
                "{caches:?}, strip {strip}"
            );
        }
    }

    /// A 48 KiB L1d gives blocking widths off the multiples of 64 that the
    /// bit-sliced schedule takes as orders.
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    mod bit_sliced_orders_at_48_kib_l1d {
        use super::*;
        use crate::reference::{Routes, SlicedProduct};

        fn blockings() -> [Gf256GemmBlocking; 2] {
            [1280 << 10, 2 << 20].map(|l2| {
                let caches = HostCaches {
                    l1d: 48 << 10,
                    l2,
                    line: 64,
                };
                Gf256GemmBlocking::for_caches(caches, 32)
            })
        }

        fn takes(routes: Routes, n: usize, blocking: Gf256GemmBlocking) -> bool {
            let shape = GemmShape { m: n, k: n, n };
            crate::gf2m::gf256_karatsuba::takes_bit_sliced_route(routes, &shape, blocking)
        }

        #[test]
        fn the_default_declines_the_rounded_width_and_takes_its_double() {
            crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(1), || {
                for blocking in blockings() {
                    let order = blocking.width() / 64 * 64;
                    assert!(!takes(Routes::AUTOMATIC, order, blocking), "{blocking:?}");
                    assert!(
                        takes(Routes::AUTOMATIC, 2 * order, blocking),
                        "{blocking:?}"
                    );
                }
            });
        }

        #[test]
        fn a_forced_minimum_admits_the_rounded_width() {
            let routes = Routes::AUTOMATIC
                .with_sliced_product(SlicedProduct::FromOrder(NonZeroUsize::new(64).unwrap()));
            for blocking in blockings() {
                let order = blocking.width() / 64 * 64;
                assert!(takes(routes, order, blocking), "{blocking:?}");
            }
        }
    }

    #[test]
    fn the_untranspose_is_the_same_at_every_tile() {
        for (k, n) in [
            (0usize, 5usize),
            (5, 0),
            (1, 1),
            (7, 13),
            (64, 65),
            (130, 67),
        ] {
            let b_t: Vec<u8> = (0..n * k).map(|i| (i * 31 + 7) as u8).collect();
            let expected: Vec<u8> = (0..k * n).map(|i| b_t[(i % n) * k + i / n]).collect();
            for tile in [1usize, 2, 3, 7, 63, 64, 65, 200] {
                assert_eq!(
                    restore_aligned(
                        crate::reference::Ordinary,
                        &mut Vec::new(),
                        &b_t,
                        &GemmShape { m: 1, k, n },
                        Gf256GemmBlocking::new(
                            NonZeroUsize::MIN,
                            NonZeroUsize::MIN,
                            NonZeroUsize::new(tile).unwrap()
                        ),
                        false,
                        |byte| *byte
                    )
                    .0,
                    expected,
                    "{k}x{n} at tile {tile}"
                );
            }
        }
    }

    #[test]
    fn the_element_route_accumulates_products_at_every_byte_offset() {
        let key = crate::gf2m::POLY_11D as u8;
        let table = &split_tables(key)[0x57];
        for length in [0usize, 1, 63, 64, 65, 137] {
            for destination_offset in 0..=7usize {
                for source_offset in 0..=7usize {
                    let source: Vec<u8> = (0..length + source_offset)
                        .map(|i| (i * 7 + 3) as u8)
                        .collect();
                    let initial: Vec<u8> = (0..length + destination_offset)
                        .map(|i| (i * 13 + 5) as u8)
                        .collect();
                    let mut destination = initial.clone();

                    axpy_elements(
                        &mut destination[destination_offset..],
                        &source[source_offset..],
                        table,
                        |byte| *byte,
                        |slot, product| *slot ^= product,
                    );

                    assert_eq!(
                        &destination[..destination_offset],
                        &initial[..destination_offset],
                        "the kernel wrote before its destination window"
                    );
                    for i in 0..length {
                        assert_eq!(
                            destination[destination_offset + i],
                            initial[destination_offset + i]
                                ^ schoolbook_product(0x57, source[source_offset + i], key),
                            "length {length}, offsets {destination_offset}/{source_offset}, index {i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_dispatch_declines_every_configuration_outside_single_word_gf256() {
        assert!(
            gf256_table_dispatch(8, true, crate::gf2m::POLY_11D as u8, permit(true), || true)
                .is_some()
        );
        assert_eq!(last_gf256_table_lane(), Gf256TableLane::SplitTable);

        for (degree, single_word, scalar_only, shared) in [
            (4usize, true, false, true),
            (16, true, false, true),
            (8, false, false, true),
            (8, true, true, true),
            (8, true, false, false),
        ] {
            assert!(gf256_table_dispatch(
                degree,
                single_word,
                crate::gf2m::POLY_11D as u8,
                permit(!scalar_only),
                || shared
            )
            .is_none());
            assert_eq!(last_gf256_table_lane(), Gf256TableLane::Declined);
        }
    }

    #[test]
    fn the_field_context_check_runs_only_after_the_cheap_guards_pass() {
        let mut evaluated = false;
        assert!(
            gf256_table_dispatch(16, true, crate::gf2m::POLY_11D as u8, permit(true), || {
                evaluated = true;
                true
            })
            .is_none()
        );
        assert!(!evaluated);
    }
}

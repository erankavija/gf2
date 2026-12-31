//! SIMD dispatch hooks for `Fp<P>`: [`SimdVecOps`] is the element-wise
//! dispatch used by [`crate::field::FieldVec`] and
//! [`crate::gfpn::BatchExtField`], and `Fp<P>` overrides its default-`None`
//! hooks to route through AVX2 kernels in `gf2-kernels-simd`. When the `simd`
//! feature is disabled or AVX2 is unavailable at runtime, byte GEMM defaults
//! to packed scalar dots. [`crate::reference::BytePrimeKernel`] can force the
//! Montgomery register block.

#[cfg(feature = "simd")]
mod skinny_panel;

use super::montgomery::MontConsts;
#[cfg(feature = "simd")]
use super::use_specialized_storage;
use super::Fp;
#[cfg(all(feature = "parallel", not(verify_lean)))]
use crate::field::matrix::FieldMatrix;
#[cfg(feature = "simd")]
use crate::field::matrix::PackedMatvecRoute;
#[cfg(feature = "simd")]
use crate::field::panel_gemm::{lend_buffers, with_thread_buffers, ThreadBuffers};
use crate::field::resources::{Resolution, ResourceMarker, SmallPrimeTables, TablePermit};
#[cfg(feature = "simd")]
use crate::field::FiniteField;
use crate::field::PlePanelLane;
#[cfg(all(feature = "simd", not(verify_lean)))]
use crate::tuning::{self, SkinnyOutputParams};
#[cfg(feature = "simd")]
use gf2_kernels_simd::mersenne::M31_GEMM_STRIP;
#[cfg(all(feature = "simd", not(verify_lean)))]
use gf2_kernels_simd::mersenne::{M31_GEMM_FOLD_GROUP, M31_GEMM_MAX_DEPTH, M31_GEMM_ROWS};

/// Element-wise SIMD-dispatch hook for batched base-field arithmetic.
///
/// `FieldVec::mul_vec` / `add_vec` / `sub_vec` consult the `try_simd_*`
/// methods before their scalar loops; the default `None` selects the scalar
/// loop.
pub trait SimdVecOps: Sized {
    /// Attempts a SIMD batch multiply of same-length slices; returns `None`
    /// to defer to the scalar element-wise path.
    #[inline]
    fn try_simd_mul_vec(_a: &[Self], _b: &[Self]) -> Option<Vec<Self>> {
        None
    }

    /// Attempts a SIMD batch add of same-length slices; returns `None` to
    /// defer to the scalar element-wise path.
    #[inline]
    fn try_simd_add_vec(_a: &[Self], _b: &[Self]) -> Option<Vec<Self>> {
        None
    }

    /// Attempts a SIMD batch subtract of same-length slices; returns `None`
    /// to defer to the scalar element-wise path.
    #[inline]
    fn try_simd_sub_vec(_a: &[Self], _b: &[Self]) -> Option<Vec<Self>> {
        None
    }

    /// Attempts a SIMD dot product `∑ a[i] · b[i]` of same-length slices,
    /// equal to the scalar `dot_product_slices` result; returns `None` to
    /// defer to the chunked `mul_product_sum_wide` loop in
    /// `crate::field::vec::dot_product_slices`.
    #[inline]
    fn try_simd_dot_vec(_a: &[Self], _b: &[Self]) -> Option<Self> {
        None
    }
}

// These base-field types inherit the default `None` hooks, so `FieldVec`'s
// element-wise ops use their scalar zip/map loop for them.

impl<V: crate::gf2m::UintExt> SimdVecOps for crate::gf2m::Gf2mElement_<V> {}

// `Gf2mWide` participates in `FieldMatrix::gemm` paths but has no
// dedicated SIMD batch hooks (its multiply is already vectorised via
// `gf2_kernels_simd::gf2m_wide`).
impl<
        const N: usize,
        Cfg: crate::gf2m::Gf2mWideConfig<N>,
        R: crate::field::resources::ResourceMarker,
    > SimdVecOps for crate::gf2m::Gf2mWide<N, Cfg, R>
{
}

// Goldilocks uses the dedicated `GoldilocksFp` scalar reducer; no
// byte/word-lane SIMD batch path applies because the storage is a full
// `u64` Goldilocks residue.
impl SimdVecOps for crate::gfp::specialized::GoldilocksFp {}

// Tower extensions over `Fp<P>` route through `BatchExtField`'s SoA
// kernels rather than the element-wise `SimdVecOps` hooks; the trait is
// still implemented (with the default `None` returns) so the
// `dot_product_slices` bound is satisfied for `FieldMatrix::<QuadraticExt<C>>`
// and `FieldMatrix::<CubicExt<C>>`.
impl<C: crate::gfpn::ExtConfig> SimdVecOps for crate::gfpn::QuadraticExt<C> {}
impl<C: crate::gfpn::ExtConfig> SimdVecOps for crate::gfpn::CubicExt<C> {}

// Dispatch-order invariant: the exact-prime tests (`P == 65537`, `P == M31`)
// precede the range tests, which precede the generic Montgomery fallback,
// and `fp_generic_enabled` excludes every prime an earlier branch owns. The
// tests `m31_simd_mul_matches_scalar_across_boundary_lens` and
// `specialized_primes_do_not_use_generic_montgomery_path` guard it.
impl<const P: u64, M: ResourceMarker> SimdVecOps for Fp<P, M> {
    #[inline]
    fn try_simd_mul_vec(a: &[Self], b: &[Self]) -> Option<Vec<Self>> {
        if P == 65537 {
            return fp65537_try_mul_vec::<P, M>(a, b);
        }
        if P == M31 {
            return fpm31_try_mul_vec::<P, M>(a, b);
        }
        if P <= 251 {
            return fp_small_try_mul_vec::<P, M>(a, b);
        }
        if P >= 252 && P < 65536 {
            return fp_medium_try_mul_vec::<P, M>(a, b);
        }
        fp_generic_try_mul_vec::<P, M>(a, b)
    }

    #[inline]
    fn try_simd_add_vec(a: &[Self], b: &[Self]) -> Option<Vec<Self>> {
        if P == 65537 {
            return fp65537_try_add_vec::<P, M>(a, b);
        }
        if P <= 251 {
            return fp_small_try_add_vec::<P, M>(a, b);
        }
        if P >= 252 && P < 65536 {
            return fp_medium_try_add_vec::<P, M>(a, b);
        }
        fp_generic_try_add_vec::<P, M>(a, b)
    }

    #[inline]
    fn try_simd_sub_vec(a: &[Self], b: &[Self]) -> Option<Vec<Self>> {
        if P == 65537 {
            return fp65537_try_sub_vec::<P, M>(a, b);
        }
        if P <= 251 {
            return fp_small_try_sub_vec::<P, M>(a, b);
        }
        if P >= 252 && P < 65536 {
            return fp_medium_try_sub_vec::<P, M>(a, b);
        }
        fp_generic_try_sub_vec::<P, M>(a, b)
    }

    #[inline]
    fn try_simd_dot_vec(a: &[Self], b: &[Self]) -> Option<Self> {
        if P <= 251 && P >= 3 {
            return fp_small_try_dot_vec::<P, M>(a, b);
        }
        None
    }
}

const M31: u64 = (1u64 << 31) - 1;

#[cfg(feature = "simd")]
#[inline]
fn fpm31_pack<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u32> {
    debug_assert_eq!(P, M31, "fpm31_pack: P must be 2^31 - 1");
    xs.iter().map(|x| x.raw_storage() as u32).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fpm31_unpack<const P: u64, M: ResourceMarker>(xs: &[u32]) -> Vec<Fp<P, M>> {
    debug_assert_eq!(P, M31, "fpm31_unpack: P must be 2^31 - 1");
    xs.iter()
        .map(|&x| Fp::<P, M>::from_raw_storage(x as u64))
        .collect()
}

#[cfg(feature = "simd")]
fn fpm31_try_mul_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    debug_assert_eq!(P, M31, "fpm31_try_mul_vec: P must be 2^31 - 1");
    let fns = crate::simd::maybe_mersenne()?;
    let n = a.len();
    let a_u32 = fpm31_pack::<P, M>(a);
    let b_u32 = fpm31_pack::<P, M>(b);
    let mut out = vec![0u32; n];
    (fns.m31_batch_mul_fn)(&a_u32, &b_u32, &mut out);
    Some(fpm31_unpack::<P, M>(&out))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fpm31_try_mul_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(all(feature = "simd", not(verify_lean)))]
enum M31GemmTraversal {
    Strips { slab_depth: usize },
    Panels { fringe_depth: usize },
}

#[cfg(all(feature = "simd", not(verify_lean)))]
struct M31GemmPlan {
    slab_bytes: usize,
    traversal: M31GemmTraversal,
    panel_cols: usize,
    packed_depth: usize,
    right_words: usize,
    output_words: usize,
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn m31_gemm_plan(
    choice: crate::reference::Routes,
    shape: (usize, usize, usize),
) -> Option<M31GemmPlan> {
    let caches = tuning::host_caches();
    M31GemmPlan::new(shape, tuning::skinny_output(choice), caches)
}

#[cfg(all(feature = "simd", not(verify_lean)))]
impl M31GemmPlan {
    fn new(
        shape: (usize, usize, usize),
        options: tuning::SkinnyOutputGemm,
        caches: crate::compute::HostCaches,
    ) -> Option<Self> {
        use tuning::SkinnyOutputRoute;

        let (m, k, n) = shape;
        if m == 0 || k == 0 || n == 0 || options.route == SkinnyOutputRoute::Baseline {
            return None;
        }
        m.checked_mul(k)?;
        k.checked_mul(n)?;
        m.checked_mul(n)?;
        let strip = M31_GEMM_STRIP;
        let fold = M31_GEMM_FOLD_GROUP;
        let strip_bytes = size_of::<u32>() * strip;
        let output_words = m.checked_mul(strip)?;
        let h1 = options.slab_bytes.map_or(caches.l1d / 2, |v| v.get());
        let params = SkinnyOutputParams {
            auto_enabled: true,
            min_rows: M31_GEMM_ROWS,
            min_inner: fold,
            min_cols: strip,
            max_cols: h1 / (fold * strip * size_of::<Fp<M31>>()) * strip,
            cols_per_group: strip,
            bytes_per_group: strip_bytes,
            resident_depth: k,
            padded_output: false,
            max_bytes: caches.l2 / 2,
        };
        if options.route == SkinnyOutputRoute::Auto && !params.admits_minima(shape, options) {
            return None;
        }

        // Reserve room for two output rows and their slab contributions in L1.
        let output_bytes = 2 * strip_bytes * M31_GEMM_ROWS;
        let depth_bytes = size_of::<u32>() * (strip + M31_GEMM_ROWS);
        let l1_depth = (h1.checked_sub(output_bytes)? / depth_bytes).min(M31_GEMM_MAX_DEPTH);
        let slab_depth = if k < fold {
            (k <= l1_depth).then_some(k)?
        } else {
            k.min(l1_depth / fold * fold)
        };
        if slab_depth == 0 {
            return None;
        }
        if params.fits(m, n, options) {
            return Some(Self {
                slab_bytes: h1,
                traversal: M31GemmTraversal::Strips { slab_depth },
                panel_cols: strip,
                packed_depth: k,
                right_words: k.checked_mul(strip)?,
                output_words,
            });
        }
        let width = options.max_cols.map_or(params.max_cols, |v| v.get());
        if options.route == SkinnyOutputRoute::Auto && options.max_cols.is_some() && n > width {
            return None;
        }
        let h2 = options.max_bytes.map_or(params.max_bytes, |v| v.get());
        Self::blocked(
            shape,
            options.route,
            width,
            (h1, h2),
            l1_depth,
            output_words,
        )
    }

    #[inline(never)]
    fn blocked(
        shape: (usize, usize, usize),
        route: tuning::SkinnyOutputRoute,
        width: usize,
        (h1, h2): (usize, usize),
        l1_depth: usize,
        output_words: usize,
    ) -> Option<Self> {
        use std::alloc::Layout;
        let (m, k, n) = shape;
        for elements in [m * k, k * n, m * n] {
            Layout::array::<Fp<M31>>(elements).ok()?;
        }
        Layout::array::<u32>(output_words).ok()?;
        let strip = M31_GEMM_STRIP;
        let fold = M31_GEMM_FOLD_GROUP;
        let force = route == tuning::SkinnyOutputRoute::ForceSkinny;
        let l2_strip_rows = h2 / (size_of::<u32>() * strip);
        if l2_strip_rows == 0 || (width == 0 && !force) {
            return None;
        }
        let budget_strips = l2_strip_rows / k.min(fold);
        let panel_strips = n
            .div_ceil(strip)
            .min((width / strip).max(1))
            .min(budget_strips.max(usize::from(force)));
        if panel_strips == 0 {
            return None;
        }
        let panel_cols = if width > 0 && width < strip {
            width.min(n)
        } else {
            (panel_strips * strip).min(n)
        };

        // Only interior slabs need fold alignment. ForceSkinny can stream
        // partial groups when L2 fits fewer than one fold of a single strip.
        let panel_depth = |cols: usize| {
            let capacity = l1_depth.min(l2_strip_rows / cols.div_ceil(strip));
            if k <= capacity {
                k
            } else if capacity < fold {
                capacity
            } else {
                capacity / fold * fold
            }
        };
        let packed_depth = panel_depth(panel_cols);
        let fringe_cols = (n - 1) % panel_cols + 1;
        let fringe_depth = panel_depth(fringe_cols);
        let packed_words =
            |cols: usize, depth: usize| cols.div_ceil(strip).checked_mul(strip)?.checked_mul(depth);
        let right_words =
            packed_words(panel_cols, packed_depth)?.max(packed_words(fringe_cols, fringe_depth)?);
        Layout::array::<u32>(right_words).ok()?;
        Some(Self {
            slab_bytes: h1,
            traversal: M31GemmTraversal::Panels { fringe_depth },
            panel_cols,
            packed_depth,
            right_words,
            output_words,
        })
    }

    fn apply_slab(
        &self,
        fns: &gf2_kernels_simd::mersenne::MersenneFns,
        left: &[u32],
        stride: usize,
        right: &[u32],
        acc: &mut [u32],
    ) {
        // The depth plan reserves room for at least a row pair beside the strip.
        let depth = right.len() / M31_GEMM_STRIP;
        let resident_rows =
            (self.slab_bytes / size_of::<u32>() - right.len()) / (depth + 2 * M31_GEMM_STRIP);
        let tile = (1 << resident_rows.ilog2()).min(acc.len() / M31_GEMM_STRIP);
        for (src, dst) in left
            .chunks(tile * stride)
            .zip(acc.chunks_mut(tile * M31_GEMM_STRIP))
        {
            (fns.m31_gemm_slab_unchecked_fn)(src, stride, right, dst);
        }
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline(always)]
fn m31_pack_strip<const P: u64, M: ResourceMarker>(
    packed: &mut [u32],
    source: &[Fp<P, M>],
    stride: usize,
    col: usize,
    live: usize,
) {
    let (strips, _) = packed.as_chunks_mut::<M31_GEMM_STRIP>();
    for (strip, row) in strips.iter_mut().zip(source.chunks_exact(stride)) {
        let (head, tail) = strip.split_at_mut(live);
        for (dst, src) in head.iter_mut().zip(&row[col..col + live]) {
            *dst = src.raw_storage() as u32;
        }
        tail.fill(0);
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn m31_scatter_strip<const P: u64, M: ResourceMarker>(
    out: &mut [Fp<P, M>],
    acc: &[u32],
    stride: usize,
    col: usize,
    live: usize,
) {
    let (strips, _) = acc.as_chunks::<M31_GEMM_STRIP>();
    for (row, strip) in out.chunks_exact_mut(stride).zip(strips) {
        for (dst, &value) in row[col..col + live].iter_mut().zip(strip) {
            *dst = Fp::from_raw_storage(u64::from(value));
        }
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn m31_pack_panel<const P: u64, M: ResourceMarker>(
    packed: &mut [u32],
    right: RightOperand<'_, Fp<P, M>>,
    (k, n): (usize, usize),
    inner: usize,
    col: usize,
    cols: usize,
    depth: usize,
) {
    let source = match right {
        RightOperand::RowMajor(b) => &b[inner * n..(inner + depth) * n],
        RightOperand::Transposed(bt) => {
            for (strip, columns) in packed
                .chunks_exact_mut(depth * M31_GEMM_STRIP)
                .zip(bt[col * k..(col + cols) * k].chunks(k * M31_GEMM_STRIP))
            {
                let (rows, _) = strip.as_chunks_mut::<M31_GEMM_STRIP>();
                let live = columns.len() / k;
                if live < M31_GEMM_STRIP {
                    for row in &mut *rows {
                        row[live..].fill(0);
                    }
                }
                for (lane, column) in columns.chunks_exact(k).enumerate() {
                    for (row, value) in rows.iter_mut().zip(&column[inner..inner + depth]) {
                        row[lane] = value.raw_storage() as u32;
                    }
                }
            }
            return;
        }
    };
    let g = M31_GEMM_STRIP;
    if cols <= g {
        m31_pack_strip(packed, source, n, col, cols);
        return;
    }
    // Reuse each group of source rows across neighboring strips.
    for t in (0..depth).step_by(M31_GEMM_FOLD_GROUP) {
        let end = (t + M31_GEMM_FOLD_GROUP).min(depth);
        let rows = &source[t * n..end * n];
        for (j, strip) in packed.chunks_exact_mut(depth * g).enumerate() {
            let offset = j * g;
            m31_pack_strip(
                &mut strip[t * g..end * g],
                rows,
                n,
                col + offset,
                (cols - offset).min(g),
            );
        }
    }
}

#[cfg(all(feature = "parallel", feature = "simd", not(verify_lean)))]
pub(crate) fn m31_rows_fill_pool<B: FiniteField>(
    choice: crate::reference::Routes,
    (m, k, n): (usize, usize, usize),
    workers: usize,
) -> bool {
    use crate::field::{CoordinateLayout, PresentationCoordinates};

    // The characteristic and layout admit the field under every resource marker
    // and exclude a quotient of degree one.
    let is_m31 = B::zero_hint().is_some_and(|v| {
        let p = v.characteristic();
        (&p as &dyn std::any::Any).downcast_ref() == Some(&M31)
            && v.presentation_coordinates()
                .is_some_and(|c| c.layout() == CoordinateLayout::Prime)
    });
    if !is_m31 || !fp_m31_gemm_classical_available::<M31>() {
        return false;
    }
    let caches = tuning::host_caches();
    let (depth, cols) = M31GemmPlan::new((m, k, n), tuning::skinny_output(choice), caches)
        .map_or((k, n), |plan| (plan.packed_depth, plan.panel_cols));
    let grain = m31_row_grain(
        (m, depth, cols),
        crate::field::matrix::forced_gemm_task_rows(),
        caches.l2,
    );
    m.div_ceil(grain) == workers
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn m31_row_grain(
    (m, depth, cols): (usize, usize, usize),
    requested: Option<std::num::NonZeroUsize>,
    l2_bytes: usize,
) -> usize {
    #[cfg(not(feature = "parallel"))]
    {
        let _ = (depth, cols, requested, l2_bytes);
        m
    }
    #[cfg(feature = "parallel")]
    {
        // Amortize each fork over at least an L2's worth of word products.
        let words = (l2_bytes / size_of::<u32>()).max(1);
        let floor = words
            .div_ceil(depth.saturating_mul(cols))
            .next_multiple_of(M31_GEMM_ROWS);
        let groups = m / floor;
        if requested.is_none() && groups < 2 {
            return m;
        }
        let workers = crate::field::panel_gemm::base_product_workers();
        if workers <= 1 {
            return m;
        }
        if let Some(rows) = requested {
            let grain = rows.get().min(m);
            return if crate::field::panel_gemm::in_parallel_base_batch() {
                grain.max(m.div_ceil(workers))
            } else {
                grain
            };
        }
        m.div_ceil(groups.min(workers))
            .next_multiple_of(M31_GEMM_ROWS)
            .min(m)
    }
}

/// The output rows of one product and its matching raw rows, each slice
/// holding `rows` whole rows.
#[cfg(all(feature = "simd", not(verify_lean)))]
struct RowSegment<'a, T, U> {
    rows: usize,
    out: &'a mut [T],
    raw: &'a mut [U],
}

/// Runs `apply(segment, first_row, out, raw)` over row tasks of `grain`
/// rows each, counted through the concatenated rows of `segments`, and
/// returns the number of tasks. A task spanning a segment boundary runs one
/// piece per segment in order. A single task runs on the caller.
#[cfg(all(feature = "simd", not(verify_lean)))]
fn gemm_row_tasks<T: Send, U: Send>(
    grain: usize,
    segments: &mut [RowSegment<'_, T, U>],
    apply: impl Fn(usize, usize, &mut [T], &mut [U]) + Sync,
) -> usize {
    let total: usize = segments.iter().map(|segment| segment.rows).sum();
    debug_assert!(grain > 0 || total == 0);
    #[cfg(feature = "parallel")]
    if grain < total {
        use rayon::prelude::*;
        let mut pieces = Vec::with_capacity(total.div_ceil(grain) + segments.len());
        let mut offset = 0;
        for (index, segment) in segments.iter_mut().enumerate() {
            let (out_width, raw_width) = (
                segment.out.len() / segment.rows.max(1),
                segment.raw.len() / segment.rows.max(1),
            );
            let mut start = 0;
            while start < segment.rows {
                let task = (offset + start) / grain;
                let end = ((task + 1) * grain - offset).min(segment.rows);
                let rows = end - start;
                let out;
                (out, segment.out) =
                    std::mem::take(&mut segment.out).split_at_mut(rows * out_width);
                let raw;
                (raw, segment.raw) =
                    std::mem::take(&mut segment.raw).split_at_mut(rows * raw_width);
                pieces.push((task, index, start, out, raw));
                start = end;
            }
            offset += segment.rows;
        }
        crate::field::matrix::exclude_pool_waits(|| {
            pieces
                .par_chunk_by_mut(|left, right| left.0 == right.0)
                .for_each(|task| {
                    for (_, segment, start, out, raw) in task {
                        apply(*segment, *start, out, raw);
                    }
                });
        });
        return total.div_ceil(grain);
    }
    for (index, segment) in segments.iter_mut().enumerate() {
        apply(index, 0, segment.out, segment.raw);
    }
    1
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline]
fn m31_rows<const P: u64, M: ResourceMarker>(
    grain: usize,
    n: usize,
    out: &mut [Fp<P, M>],
    acc: &mut [u32],
    apply: impl Fn(usize, &mut [Fp<P, M>], &mut [u32]) + Sync,
) {
    let rows = out.len() / n;
    gemm_row_tasks(
        grain,
        &mut [RowSegment {
            rows,
            out,
            raw: acc,
        }],
        |_, start, out, acc| apply(start, out, acc),
    );
}

#[cfg(all(feature = "simd", not(verify_lean)))]
pub(super) fn fp_m31_try_gemm<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    rhs: RightOperand<'_, Fp<P, M>>,
    shape: (usize, usize, usize),
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    let (RightOperand::RowMajor(b) | RightOperand::Transposed(b)) = rhs;
    let (m, k, n) = shape;
    if P != M31
        || m.checked_mul(k) != Some(a.len())
        || k.checked_mul(n) != Some(b.len())
        || m.checked_mul(n) != Some(out.len())
    {
        return false;
    }
    let Some(fns) = crate::simd::maybe_mersenne() else {
        return false;
    };
    let caches = tuning::host_caches();
    let Some(plan) = M31GemmPlan::new(shape, tuning::skinny_output(choice), caches) else {
        return false;
    };
    let requested = crate::field::matrix::forced_gemm_task_rows();

    with_gemm_buffers::<P, M, _>(scratch, |scratch| {
        let [left, right, acc] = &mut scratch.m31;
        if left
            .try_reserve(a.len().saturating_sub(left.len()))
            .is_err()
            || right
                .try_reserve(plan.right_words.saturating_sub(right.len()))
                .is_err()
            || acc
                .try_reserve(plan.output_words.saturating_sub(acc.len()))
                .is_err()
        {
            return false;
        }
        left.resize(a.len(), 0);
        right.resize(plan.right_words, 0);
        acc.resize(plan.output_words, 0);
        for (dst, src) in left.iter_mut().zip(a) {
            *dst = src.raw_storage() as u32;
        }
        let grain = m31_row_grain(
            (m, plan.packed_depth, plan.panel_cols),
            requested,
            caches.l2,
        );
        let scratch = (left.as_slice(), right.as_mut_slice(), acc.as_mut_slice());
        match plan.traversal {
            M31GemmTraversal::Strips { slab_depth } => {
                if grain < m {
                    m31_gemm_strips::<P, true, M>(
                        &plan,
                        slab_depth,
                        scratch,
                        rhs,
                        (k, n, grain),
                        out,
                        fns,
                    );
                } else {
                    m31_gemm_strips::<P, false, M>(
                        &plan,
                        slab_depth,
                        scratch,
                        rhs,
                        (k, n, grain),
                        out,
                        fns,
                    );
                }
            }
            M31GemmTraversal::Panels { fringe_depth } => {
                let shape = (k, n, grain);
                if grain < m {
                    m31_gemm_panels::<P, true, M>(
                        &plan,
                        fringe_depth,
                        scratch,
                        rhs,
                        shape,
                        out,
                        fns,
                    );
                } else {
                    m31_gemm_panels::<P, false, M>(
                        &plan,
                        fringe_depth,
                        scratch,
                        rhs,
                        shape,
                        out,
                        fns,
                    );
                }
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        record_executed_prime_gemm_route(PrimeGemmRoute::Mersenne31RowMajor);
        true
    })
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline(never)]
fn m31_gemm_strips<const P: u64, const PARALLEL: bool, M: ResourceMarker>(
    plan: &M31GemmPlan,
    slab_depth: usize,
    (left, right, acc): (&[u32], &mut [u32], &mut [u32]),
    rhs: RightOperand<'_, Fp<P, M>>,
    (k, n, grain): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    fns: &gf2_kernels_simd::mersenne::MersenneFns,
) {
    let g = M31_GEMM_STRIP;
    for col in (0..n).step_by(g) {
        let live = (n - col).min(g);
        m31_pack_panel(right, rhs, (k, n), 0, col, live, k);
        if PARALLEL {
            m31_rows(grain, n, out, acc, |start, out, acc| {
                m31_apply_strip(
                    plan,
                    fns,
                    slab_depth,
                    &left[start * k..],
                    right,
                    (k, n, col, live),
                    (out, acc),
                );
            });
        } else {
            m31_apply_strip(
                plan,
                fns,
                slab_depth,
                left,
                right,
                (k, n, col, live),
                (out, acc),
            );
        }
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline(always)]
fn m31_apply_strip<const P: u64, M: ResourceMarker>(
    plan: &M31GemmPlan,
    fns: &gf2_kernels_simd::mersenne::MersenneFns,
    slab_depth: usize,
    left: &[u32],
    right: &[u32],
    (k, n, col, live): (usize, usize, usize, usize),
    (out, acc): (&mut [Fp<P, M>], &mut [u32]),
) {
    acc.fill(0);
    for (slab, rhs) in right.chunks(slab_depth * M31_GEMM_STRIP).enumerate() {
        plan.apply_slab(fns, &left[slab * slab_depth..], k, rhs, acc);
    }
    m31_scatter_strip(out, acc, n, col, live);
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline(never)]
fn m31_gemm_panels<const P: u64, const PARALLEL: bool, M: ResourceMarker>(
    plan: &M31GemmPlan,
    fringe_depth: usize,
    scratch: (&[u32], &mut [u32], &mut [u32]),
    rhs: RightOperand<'_, Fp<P, M>>,
    (k, n, grain): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    fns: &gf2_kernels_simd::mersenne::MersenneFns,
) {
    let (left, right, acc) = scratch;
    let g = M31_GEMM_STRIP;
    for panel in (0..n).step_by(plan.panel_cols) {
        let cols = plan.panel_cols.min(n - panel);
        let packed_depth = if cols == plan.panel_cols {
            plan.packed_depth
        } else {
            fringe_depth
        };
        for inner in (0..k).step_by(packed_depth) {
            let depth = packed_depth.min(k - inner);
            let strip_words = depth * g;
            let packed = &mut right[..cols.div_ceil(g) * strip_words];
            m31_pack_panel(packed, rhs, (k, n), inner, panel, cols, depth);
            let shape = (k, n, inner);
            let span = (panel, cols, strip_words);
            if PARALLEL {
                m31_rows(grain, n, out, acc, |start, out, acc| {
                    m31_apply_panel(
                        plan,
                        fns,
                        &left[start * k..],
                        packed,
                        shape,
                        span,
                        (out, acc),
                    );
                });
            } else {
                m31_apply_panel(plan, fns, left, packed, shape, span, (out, acc));
            }
        }
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
#[inline(always)]
fn m31_apply_panel<const P: u64, M: ResourceMarker>(
    plan: &M31GemmPlan,
    fns: &gf2_kernels_simd::mersenne::MersenneFns,
    left: &[u32],
    packed: &[u32],
    (k, n, inner): (usize, usize, usize),
    (panel, cols, strip_words): (usize, usize, usize),
    (out, acc): (&mut [Fp<P, M>], &mut [u32]),
) {
    let g = M31_GEMM_STRIP;
    for (j, strip) in packed.chunks_exact(strip_words).enumerate() {
        let col = panel + j * g;
        let live = (cols - j * g).min(g);
        if inner == 0 {
            acc.fill(0);
        } else {
            m31_pack_strip(acc, out, n, col, live);
        }
        plan.apply_slab(fns, &left[inner..], k, strip, acc);
        m31_scatter_strip(out, acc, n, col, live);
    }
}

/// Whole-GEMM fast path for `Fp<2^31 - 1>` (Mersenne31) using the
/// AVX2 `m31_batch_dot_fn` kernel.
///
/// Packs `a` (`m × k` row-major) and `b_t` (`n × k` row-major, already
/// transposed by the caller) once into `u32` buffers; `Fp<M31>` storage is
/// canonical, so the pack is a truncation. Runs one batch dot per cell of
/// `out` (`m × n` row-major).
///
/// Returns `true` when the kernel populated `out`; `false` when the
/// field is not M31, a dimension is zero, the `simd` feature is disabled,
/// or AVX2 is unavailable at runtime.
#[cfg(feature = "simd")]
pub(crate) fn fp_m31_try_gemm_classical<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    if P != M31 {
        return false;
    }
    if m == 0 || k == 0 || n == 0 {
        return false;
    }
    debug_assert_eq!(a.len(), m * k, "fp_m31_try_gemm_classical: a shape");
    debug_assert_eq!(b_t.len(), n * k, "fp_m31_try_gemm_classical: b_t shape");
    debug_assert_eq!(out.len(), m * n, "fp_m31_try_gemm_classical: out shape");

    let Some(fns) = crate::simd::maybe_mersenne() else {
        return false;
    };

    with_gemm_buffers::<P, M, _>(scratch, |scratch| {
        let [a_u32, bt_u32, _] = &mut scratch.m31;
        a_u32.resize(m * k, 0u32);
        bt_u32.resize(n * k, 0u32);
        for (dst, src) in a_u32.iter_mut().zip(a.iter()) {
            *dst = src.raw_storage() as u32;
        }
        for (dst, src) in bt_u32.iter_mut().zip(b_t.iter()) {
            *dst = src.raw_storage() as u32;
        }

        let apply = |start: usize, rows: &mut [Fp<P, M>]| {
            for (row, a_row) in rows
                .chunks_exact_mut(n)
                .zip(a_u32[start * k..].chunks_exact(k))
            {
                for (cell, bt_row) in row.iter_mut().zip(bt_u32.chunks_exact(k)) {
                    let dot = (fns.m31_batch_dot_fn)(a_row, bt_row);
                    *cell = Fp::<P, M>::from_raw_storage(dot as u64);
                }
            }
        };
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        {
            use rayon::prelude::*;
            let grain = m31_row_grain(
                (m, k, n),
                crate::field::matrix::forced_gemm_task_rows(),
                tuning::host_caches().l2,
            );
            if grain < m {
                return crate::field::matrix::exclude_pool_waits(|| {
                    out.par_chunks_mut(grain * n)
                        .enumerate()
                        .for_each(|(i, part)| apply(i * grain, part));
                });
            }
        }
        apply(0, out);
    });
    #[cfg(any(test, feature = "test-support"))]
    record_executed_prime_gemm_route(PrimeGemmRoute::Mersenne31Dot);
    true
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_m31_try_gemm_classical<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b_t: &[Fp<P, M>],
    _m: usize,
    _k: usize,
    _n: usize,
    _out: &mut [Fp<P, M>],
    _scratch: Loan<'_>,
) -> bool {
    false
}

/// Non-allocating availability probe for `fp_m31_try_gemm_classical`.
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp_m31_gemm_classical_available<const P: u64>() -> bool {
    P == M31 && crate::simd::maybe_mersenne().is_some()
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_m31_gemm_classical_available<const P: u64>() -> bool {
    false
}

/// The lane width of the whole-product arm `Fp::try_simd_gemm_classical`
/// runs for `Fp<P>` at shape `m × k` by `k × n`, in its dispatch order: the
/// Mersenne31 kernel's eight `u32` lanes per AVX2 vector, then
/// [`PrimeGemmRoute::lane_width`] of [`prime_gemm_select`].
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp_gemm_lane_width<const P: u64>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> usize {
    if m > 0 && k > 0 && n > 0 && fp_m31_gemm_classical_available::<P>() {
        return M31_GEMM_STRIP;
    }
    prime_gemm_select::<P>(choice, m, k, n).lane_width()
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_gemm_lane_width<const P: u64>(
    _: crate::reference::Routes,
    _m: usize,
    _k: usize,
    _n: usize,
) -> usize {
    1
}

// The elementwise and dot-product kernels take canonical bytes in `[0, P)`.
// Their `fp_small_pack` / `fp_small_unpack` helpers convert Montgomery
// storage through `value()` / `Fp::new`; GEMM routes pack operands separately.

/// Whether the small-prime byte-lane dispatch handles `P`. `P = 2` is
/// excluded because the byte-lane Barrett constant assumes `p ≥ 3`.
#[inline]
pub(super) fn fp_small_enabled<const P: u64>() -> bool {
    P >= 3 && P <= 251
}

#[cfg(feature = "simd")]
#[inline]
fn fp_small_pack<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u8> {
    debug_assert!(fp_small_enabled::<P>());
    xs.iter().map(|x| x.value() as u8).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fp_small_unpack<const P: u64, M: ResourceMarker>(xs: &[u8]) -> Vec<Fp<P, M>> {
    debug_assert!(fp_small_enabled::<P>());
    xs.iter().map(|&x| Fp::<P, M>::new(x as u64)).collect()
}

#[cfg(feature = "simd")]
fn fp_small_try_mul_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_small_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_small()?;
    let n = a.len();
    let a_u8 = fp_small_pack::<P, M>(a);
    let b_u8 = fp_small_pack::<P, M>(b);
    let mut out = vec![0u8; n];
    (fns.batch_mul_fn)(&a_u8, &b_u8, P as u8, &mut out);
    Some(fp_small_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_small_try_add_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_small_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_small()?;
    let n = a.len();
    let a_u8 = fp_small_pack::<P, M>(a);
    let b_u8 = fp_small_pack::<P, M>(b);
    let mut out = vec![0u8; n];
    (fns.batch_add_fn)(&a_u8, &b_u8, P as u8, &mut out);
    Some(fp_small_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_small_try_sub_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_small_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_small()?;
    let n = a.len();
    let a_u8 = fp_small_pack::<P, M>(a);
    let b_u8 = fp_small_pack::<P, M>(b);
    let mut out = vec![0u8; n];
    (fns.batch_sub_fn)(&a_u8, &b_u8, P as u8, &mut out);
    Some(fp_small_unpack::<P, M>(&out))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_small_try_mul_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_small_try_add_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_small_try_sub_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(feature = "simd")]
fn fp_small_try_dot_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Fp<P, M>> {
    if !fp_small_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_small()?;
    if a.is_empty() {
        return Some(Fp::<P, M>::new(0));
    }
    let a_u8 = fp_small_pack::<P, M>(a);
    let b_u8 = fp_small_pack::<P, M>(b);
    let canonical = (fns.batch_dot_fn)(&a_u8, &b_u8, P as u8);
    Some(Fp::<P, M>::new(canonical as u64))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_small_try_dot_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Fp<P, M>> {
    None
}

/// Output columns from which a short-row GF(251) Schur update takes the
/// f32 tile kernel. A fixed value under the owner's exception to the
/// structural and caller-override clauses of
/// `@/inv/structural-performance-defaults`.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) const SCHUR_F32_MIN_COLS: usize = 512;

#[derive(Clone, Copy)]
pub(super) enum RightOperand<'a, T> {
    RowMajor(&'a [T]),
    Transposed(&'a [T]),
}

/// Without a lookup the right factor still has to cancel one storage scale.
#[inline]
fn canonical_byte<const P: u64, M: ResourceMarker>(x: Fp<P, M>) -> u8 {
    if const { MontConsts::<P>::R_MOD_P == 1 } {
        x.raw_storage() as u8
    } else {
        x.value() as u8
    }
}

#[inline]
fn pack_canonical_bytes<const P: u64, M: ResourceMarker>(bytes: &mut [u8], values: &[Fp<P, M>]) {
    for (dst, x) in bytes.iter_mut().zip(values) {
        *dst = canonical_byte(*x);
    }
}

impl<const P: u64, M: ResourceMarker> RightOperand<'_, Fp<P, M>> {
    fn pack(
        self,
        choice: crate::reference::Routes,
        dest: &mut [u8],
        k: usize,
        n: usize,
        from_mont: Option<&[u8; 256]>,
        lanes: usize,
    ) {
        match self {
            Self::Transposed(values) => match from_mont {
                Some(table) => pack_small_prime_canonical(dest, values, table),
                None => pack_canonical_bytes(dest, values),
            },
            Self::RowMajor(values) => {
                let tile = match choice.transpose_tile.value() {
                    Some(bytes) => bytes,
                    None => {
                        let cells = crate::tuning::host_caches().l1d
                            / (size_of::<Fp<P, M>>() + size_of::<u8>());
                        let side = cells.isqrt().max(1);
                        let lanes = lanes.min(side);
                        side / lanes * lanes
                    }
                };
                #[cfg(test)]
                crate::field::matrix::record_gemm_observation(|o| o.transpose_tile = Some(tile));
                match from_mont {
                    Some(table) => {
                        crate::matrix_like::pack_transposed_bytes(values, (k, n), dest, tile, |x| {
                            table[usize::from(x.raw_storage() as u8)]
                        })
                    }
                    None => {
                        crate::matrix_like::pack_transposed_bytes(values, (k, n), dest, tile, |x| {
                            canonical_byte(*x)
                        })
                    }
                }
            }
        }
    }
}

#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) struct SchurDepth {
    packed: usize,
    exact: usize,
}

/// Panel and reduction depths of an admitted Schur update,
/// before detecting the Schur kernel. A byte-lane Schur update can consume row-major
/// B even when ordinary GEMM prefers its integer dot. GF(251) takes the
/// update from [`SCHUR_F32_MIN_COLS`] columns, or from one full column tile once
/// two complete row tiles reuse the packed right panel, wherever ordinary
/// GEMM runs a vector byte kernel and skinny outputs are not forced.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) fn schur_depth<const P: u64>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> Option<SchurDepth> {
    use crate::tuning::SkinnyOutputRoute;
    use gf2_kernels_simd::fp_small_f32::{max_schur_depth, M_R, N_R};

    let route = prime_gemm_select::<P>(choice, m, k, n);
    let admitted = if P == 251 {
        let min_cols = if m >= 2 * M_R {
            SCHUR_F32_MIN_COLS.min(N_R)
        } else {
            SCHUR_F32_MIN_COLS
        };
        forced_gf251_gemm_route().is_none()
            && matches!(
                route,
                PrimeGemmRoute::ByteLaneBaseline | PrimeGemmRoute::U8Panel
            )
            && n >= min_cols
            && crate::tuning::skinny_output(choice).route != SkinnyOutputRoute::ForceSkinny
    } else {
        (P < 251 && route == PrimeGemmRoute::ByteLaneBaseline)
            || route == PrimeGemmRoute::F64Cascade
    };
    if !admitted {
        return None;
    }
    let exact = max_schur_depth(P as u16);
    let packed = if P <= 251 {
        k.min(f32_k_chunk_cap())
    } else {
        k.min(f64_k_chunk_cap()).min(exact)
    };
    choice
        .fused_admission
        .admits((m, k, n), || {
            // Each packed panel reduces its own tail. Count one write per
            // padded lane and one AVX2 operation per vector at each step
            // and reduction, against one field product per live entry.
            let reductions = k / packed * packed.div_ceil(exact) + (k % packed).div_ceil(exact);
            let lanes = if P <= 251 { 8 } else { 4 };
            let rows = m.div_ceil(M_R) as u128 * M_R as u128;
            let cols = n.div_ceil(N_R) as u128 * N_R as u128;
            let vectors = rows * (cols / lanes);
            let k = k as u128;
            m as u128 * n as u128 * k > (rows + cols + vectors) * k + vectors * reductions as u128
        })
        .then_some(SchurDepth { packed, exact })
}

/// Pack the two factors directly into the register kernel's k-major panels.
/// Multiplying the raw right word by `−R⁻¹` makes every product a negated
/// Montgomery residue, so the tile adds the product to the raw destination.
/// In automatic f32 selection, one full column tile suffices when at least
/// two complete row tiles reuse its packed right panel. The ordinary width
/// threshold applies to shorter updates. Explicit GF(251) routes take precedence.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(super) fn fp_try_schur_update<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &crate::field::matrix::MatView<'_, Fp<P, M>>,
    b: &crate::field::matrix::MatView<'_, Fp<P, M>>,
    out: &mut crate::field::matrix::MatViewMut<'_, Fp<P, M>>,
    scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> bool {
    use gf2_kernels_simd::fp_small_f32::{M_R, N_R};

    if !fp_small_enabled::<P>() && !fp_medium_eligible::<P>() {
        return false;
    }
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    let Some(SchurDepth {
        packed: depth,
        exact,
    }) = schur_depth::<P>(choice, m, k, n)
    else {
        return false;
    };
    let Some(kernel) = crate::simd::maybe_fp_small_f32() else {
        return false;
    };
    assert_eq!(b.rows(), k);
    assert_eq!((out.rows(), out.cols()), (m, n));

    // A group of exact tiles makes the packed right operand wider than a
    // single tile's working set. Reuse each strip across half an L2 of rows.
    let row_tiles = if depth > exact {
        (tuning::host_caches().l2 / 2 / size_of::<[f32; M_R]>() / depth).clamp(1, m.div_ceil(M_R))
    } else {
        1
    };
    let left_words = row_tiles * depth * M_R;
    let panels = n.div_ceil(N_R);
    let Some(right_words) = panels.checked_mul(depth).and_then(|v| v.checked_mul(N_R)) else {
        return false;
    };
    let neg_scale = const { (P - Fp::<P, M>::from_raw_storage(1).value()) as u32 };
    let byte_table: Option<&[f32; 256]> = if P <= 251 {
        small_prime_tables::<P, M>().map(|t| &*t.from_mont_f32)
    } else {
        None
    };

    let mut tiles = |left: &mut Vec<f32>, right: &mut Vec<f32>| {
        if left
            .try_reserve(left_words.saturating_sub(left.len()))
            .is_err()
            || right
                .try_reserve(right_words.saturating_sub(right.len()))
                .is_err()
        {
            return false;
        }
        // Every word read is written first, so the buffers only grow and a
        // smaller update zeroes nothing.
        if left.len() < left_words {
            left.resize(left_words, 0.0);
        }
        if right.len() < right_words {
            right.resize(right_words, 0.0);
        }
        let (left, _) = left[..left_words].as_chunks_mut::<M_R>();
        let (right, _) = right[..right_words].as_chunks_mut::<N_R>();
        let mut tile_cells = [[0u64; N_R]; M_R];
        for start in (0..k).step_by(depth) {
            let live_k = depth.min(k - start);
            #[cfg(any(test, feature = "test-support"))]
            record_prime_depth(live_k.min(exact), Some(live_k));
            let right = &mut right[..panels * live_k];
            for (j, panel) in right.chunks_exact_mut(live_k).enumerate() {
                let col = j * N_R;
                let live_n = N_R.min(n - col);
                for (t, strip) in panel.iter_mut().enumerate() {
                    let src = &b.row_slice(start + t)[col..col + live_n];
                    let (live, padding) = strip.split_at_mut(live_n);
                    padding.fill(0.0);
                    for (dst, x) in live.iter_mut().zip(src) {
                        *dst = if let Some(table) = byte_table {
                            table[(P as u8 - x.raw_storage() as u8) as usize]
                        } else {
                            (x.raw_storage() as u32 * neg_scale % P as u32) as f32
                        };
                    }
                }
            }
            for base in (0..m).step_by(row_tiles * M_R) {
                let tiles = row_tiles.min((m - base).div_ceil(M_R));
                let left = &mut left[..tiles * live_k];
                for (tile, packed) in left.chunks_exact_mut(live_k).enumerate() {
                    let i = base + tile * M_R;
                    let live_m = M_R.min(m - i);
                    // Repeating the last row fills the unused lanes of a ragged tile.
                    let rows: [_; M_R] = std::array::from_fn(|r| {
                        &a.row_slice(i + r.min(live_m - 1))[start..start + live_k]
                    });
                    for (t, step) in packed.iter_mut().enumerate() {
                        *step = rows.map(|row| f32::from(row[t].raw_storage() as u16));
                    }
                }

                for (j, panel) in right.chunks_exact(live_k).enumerate() {
                    let col = j * N_R;
                    let live_n = N_R.min(n - col);
                    for (tile, packed) in left.chunks_exact(live_k).enumerate() {
                        let i = base + tile * M_R;
                        let live_m = M_R.min(m - i);
                        // Lanes outside a ragged tile keep earlier residues.
                        for (r, row) in tile_cells[..live_m].iter_mut().enumerate() {
                            let src = &out.row_slice_mut(i + r)[col..col + live_n];
                            for (word, cell) in row.iter_mut().zip(src) {
                                *word = cell.raw_storage();
                            }
                        }
                        for (a, b) in packed.chunks(exact).zip(panel.chunks(exact)) {
                            (kernel.schur_tile_unchecked_fn)(a, b, P as u16, &mut tile_cells);
                        }
                        for (r, row) in tile_cells[..live_m].iter().enumerate() {
                            let dst = &mut out.row_slice_mut(i + r)[col..col + live_n];
                            for (cell, &word) in dst.iter_mut().zip(row) {
                                *cell = Fp::from_raw_storage(word);
                            }
                        }
                    }
                }
            }
        }
        true
    };
    // One call site keeps the tile loop in a single copy.
    with_gemm_buffers::<P, M, _>(scratch, |s| {
        let [left, right] = &mut s.f32;
        tiles(left, right)
    })
}

/// Unit lower substitution for byte primes. A Montgomery product with a
/// canonical factor is an ordinary residue product, so each row sums the
/// negated multiples of the solved rows in `u32` and reduces once per cell.
/// Declines a stored non-unit diagonal and wider primes.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(super) fn fp_try_lower_leaf<const P: u64, M: ResourceMarker>(
    a: &crate::field::matrix::MatView<'_, Fp<P, M>>,
    b: &mut crate::field::matrix::MatViewMut<'_, Fp<P, M>>,
    diagonal: crate::field::matrix::UnitDiag,
) -> bool {
    const CELLS: usize = 64;
    let m = a.rows();
    let top = P.saturating_sub(1);
    if P > 251
        || (m as u64).saturating_mul(top * top) + top > u64::from(u32::MAX)
        || (diagonal == crate::field::matrix::UnitDiag::Stored
            && (0..m).any(|i| !a.get(i, i).is_one()))
    {
        return false;
    }
    let n = b.cols();
    for k in 1..m {
        let (solved, mut rest) = b.reborrow().split_rows_mut(k);
        let solved = solved.as_view();
        let row = rest.row_slice_mut(0);
        for start in (0..n).step_by(CELLS) {
            let cells = &mut row[start..n.min(start + CELLS)];
            let mut sums = [0u32; CELLS];
            for (sum, cell) in sums.iter_mut().zip(&*cells) {
                *sum = cell.raw_storage() as u32;
            }
            for i in 0..k {
                let scale = ((P - a.get(k, i).value()) % P) as u32;
                let src = &solved.row_slice(i)[start..start + cells.len()];
                for (sum, x) in sums.iter_mut().zip(src) {
                    *sum += scale * x.raw_storage() as u32;
                }
            }
            for (cell, &sum) in cells.iter_mut().zip(&sums) {
                *cell = Fp::from_raw_storage(u64::from(sum % P as u32));
            }
        }
    }
    true
}

/// The buffers of [`fp_try_schur_update`], of the whole-product routes and of
/// [`fp_try_ple_panel_base`], kept in a caller's elimination workspace.
#[derive(Default)]
struct FpScratch<const P: u64, M: ResourceMarker> {
    gemm: PrimeGemmScratch,
    #[cfg(all(feature = "simd", not(verify_lean)))]
    panel: PanelScratch<P, M>,
    // Keeps `P` in use on the scalar lane, where only `gemm` remains.
    #[cfg(any(not(feature = "simd"), verify_lean))]
    prime: std::marker::PhantomData<Fp<P, M>>,
}

/// The pack and output buffers of the whole-product and Schur routes and of
/// the reusable medium-prime matvec, for every prime. A route takes the
/// buffers it names and overwrites every word it reads.
#[derive(Default)]
pub(crate) struct PrimeGemmScratch {
    /// Interleaved right panel of the portable integer product.
    block: Vec<u64>,
    /// Left and right operand floats.
    #[cfg(feature = "simd")]
    f32: [Vec<f32>; 2],
    /// Left, right transpose and output bytes.
    bytes: [Vec<u8>; 3],
    /// Operand, evaluation and product residues of a compact evaluation
    /// product that holds no loan, and its coefficient and evaluation sums.
    compact: (Vec<u8>, Vec<u16>),
    /// Left, right transpose, output and the kernel's packed panels. The
    /// matvec packs its vector in the first and sums its rows in the third.
    #[cfg(feature = "simd")]
    words: [Vec<u16>; 4],
    /// Canonical left and right transpose of the f64 cascade.
    #[cfg(feature = "simd")]
    floats: [Vec<f64>; 2],
    /// Left, right and accumulator words of the Mersenne31 routes.
    #[cfg(feature = "simd")]
    m31: [Vec<u32>; 3],
}

impl PrimeGemmScratch {
    /// Disjoint byte storage for the combined rows and one transpose per pair.
    #[inline]
    fn byte_panels(&mut self, rows: usize, k: usize, n: usize, pairs: usize) -> [&mut [u8]; 3] {
        let [left, right, dest] = &mut self.bytes;
        left.resize(rows * k, 0);
        right.resize(pairs * n * k, 0);
        dest.resize(rows * n, 0);
        [left, right, dest]
    }
}

/// The canonical window and the permutation buffers of one panel base.
#[cfg(all(feature = "simd", not(verify_lean)))]
#[derive(Default)]
struct PanelScratch<const P: u64, M: ResourceMarker> {
    bytes: Vec<u8>,
    words: Vec<u16>,
    row_perm: Vec<usize>,
    pivot_cols: Vec<usize>,
    indices: Vec<usize>,
    cycle: Vec<usize>,
    visited: Vec<bool>,
    cells: Vec<Fp<P, M>>,
}

#[cfg(not(verify_lean))]
impl crate::field::panel_gemm::RetainedWorkspace for PrimeGemmScratch {
    fn idle_buffer_bytes(&mut self) -> usize {
        let [left, right, out] = &self.bytes;
        let bytes = left.capacity()
            + right.capacity()
            + out.capacity()
            + self.compact.0.capacity()
            + self.compact.1.capacity() * size_of::<u16>()
            + self.block.capacity() * size_of::<u64>();
        #[cfg(not(feature = "simd"))]
        return bytes;
        #[cfg(feature = "simd")]
        return bytes
            + self.f32.iter().map(Vec::capacity).sum::<usize>() * size_of::<f32>()
            + self.words.iter().map(Vec::capacity).sum::<usize>() * size_of::<u16>()
            + self.floats.iter().map(Vec::capacity).sum::<usize>() * size_of::<f64>()
            + self.m31.iter().map(Vec::capacity).sum::<usize>() * size_of::<u32>();
    }
}

#[cfg(not(verify_lean))]
impl<const P: u64, M: ResourceMarker> crate::field::panel_gemm::RetainedWorkspace
    for FpScratch<P, M>
{
    fn idle_buffer_bytes(&mut self) -> usize {
        let gemm = self.gemm.idle_buffer_bytes();
        #[cfg(not(feature = "simd"))]
        return gemm;
        #[cfg(feature = "simd")]
        {
            let panel = &self.panel;
            gemm + panel.bytes.capacity()
                + panel.words.capacity() * size_of::<u16>()
                + (panel.row_perm.capacity()
                    + panel.pivot_cols.capacity()
                    + panel.indices.capacity()
                    + panel.cycle.capacity())
                    * size_of::<usize>()
                + panel.visited.capacity()
                + panel.cells.capacity() * size_of::<Fp<P, M>>()
        }
    }
}

/// The caller's lent workspace part, absent for a lone call.
type Loan<'a> = Option<&'a mut crate::field::panel_gemm::WorkspacePart>;

/// Runs `f` on the GEMM buffers of the lent `part`, or on fresh buffers that
/// the call frees. The thread's prime GEMM store serves as the part it lent,
/// and an elimination's or panel workspace's part holds them in its
/// [`FpScratch`]; the part is
/// drawn only here, after the route's eligibility checks.
#[inline]
fn with_gemm_buffers<const P: u64, M: ResourceMarker, R>(
    part: Loan<'_>,
    f: impl FnOnce(&mut PrimeGemmScratch) -> R,
) -> R {
    #[cfg(not(verify_lean))]
    if let Some(part) = part {
        return f(lent_gemm_buffers::<P, M>(part));
    }
    #[cfg(verify_lean)]
    let _ = part;
    f(&mut PrimeGemmScratch::default())
}

/// Runs `f` on a right panel of `words` words for the portable integer
/// product, whose packing overwrites every word it reads. A lent workspace
/// part keeps the panel of its last product. The thread's store keeps its
/// largest one.
#[inline]
pub(super) fn with_integer_panel<const P: u64, M: ResourceMarker, R>(
    part: Loan<'_>,
    words: usize,
    f: impl FnOnce(&mut [u64]) -> R,
) -> R {
    #[cfg(not(verify_lean))]
    let held = part
        .as_ref()
        .is_some_and(|part| !part.holds::<PrimeGemmScratch>());
    #[cfg(verify_lean)]
    let held = false;
    with_gemm_buffers::<P, M, _>(part, |buffers| {
        let panel = &mut buffers.block;
        if held && panel.capacity() != words {
            *panel = vec![0; words];
        }
        panel.resize(words, 0);
        f(panel)
    })
}

/// The GEMM buffers of a lent part: the thread's prime GEMM store, or the
/// [`FpScratch`] of an elimination or a panel workspace.
#[cfg(not(verify_lean))]
#[inline]
fn lent_gemm_buffers<const P: u64, M: ResourceMarker>(
    part: &mut crate::field::panel_gemm::WorkspacePart,
) -> &mut PrimeGemmScratch {
    // A type check, never a replacement: the store keeps what it holds.
    if part.holds::<PrimeGemmScratch>() {
        part.get::<PrimeGemmScratch>()
    } else {
        &mut part.get::<FpScratch<P, M>>().gemm
    }
}

/// [`FiniteField::with_gemm_scratch`] of the prime fields: `f` runs with the
/// calling thread's prime GEMM store, or with `None` when that is in use.
#[cfg(not(verify_lean))]
pub(crate) fn with_prime_gemm_store<R>(
    f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> R,
) -> R {
    crate::field::panel_gemm::with_prime_gemm_part::<PrimeGemmScratch, R>(None, f)
}

/// Runs `f` on the thread's prime GEMM store for the reusable matvec, or on
/// fresh buffers when the store is in use.
#[cfg(feature = "simd")]
fn with_matvec_buffers<R>(f: impl FnOnce(&mut PrimeGemmScratch) -> R) -> R {
    #[cfg(not(verify_lean))]
    return with_prime_gemm_store(|part| match part {
        Some(part) => f(part.get::<PrimeGemmScratch>()),
        None => f(&mut PrimeGemmScratch::default()),
    });
    #[cfg(verify_lean)]
    f(&mut PrimeGemmScratch::default())
}

/// The transposed whole-product hook and callers with a prepared word transpose.
pub(crate) fn fp_small_try_gemm_classical<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    fp_small_try_gemm(
        choice,
        a,
        RightOperand::Transposed(b_t),
        (m, k, n),
        out,
        scratch,
    )
}

/// Byte kernels accept either layout. Float cascades use the transposed hook.
pub(super) fn fp_small_try_gemm<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    right: RightOperand<'_, Fp<P, M>>,
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    if !fp_small_enabled::<P>() || m == 0 || k == 0 || n == 0 {
        return false;
    }
    let (RightOperand::RowMajor(b) | RightOperand::Transposed(b)) = right;
    if m.checked_mul(k) != Some(a.len())
        || k.checked_mul(n) != Some(b.len())
        || m.checked_mul(n) != Some(out.len())
    {
        return false;
    }
    #[cfg(not(feature = "simd"))]
    if !packed_scalar_byte_gemm(choice) {
        return false;
    }
    #[cfg(feature = "simd")]
    match prime_gemm_select::<P>(choice, m, k, n) {
        PrimeGemmRoute::U8Panel => {
            #[cfg(any(test, feature = "test-support"))]
            record_executed_prime_gemm_route(PrimeGemmRoute::U8Panel);
            let Some(fns_panel) = crate::simd::maybe_fp_small_panel() else {
                return false;
            };
            skinny_panel::gemm(a, right, (m, k, n), out, fns_panel);
            return true;
        }

        PrimeGemmRoute::ByteLaneBaseline => {
            #[cfg(any(test, feature = "test-support"))]
            record_executed_prime_gemm_route(PrimeGemmRoute::ByteLaneBaseline);
            let fns = crate::simd::maybe_fp_small().expect("selected byte-lane kernel");
            fp_small_gemm_row_panel::<P, false, FP_SMALL_AVX2_COLUMN_GROUP, M>(
                choice,
                a,
                right,
                (m, k, n),
                out,
                PrimeGemmRoute::ByteLaneBaseline.lane_width(),
                fns.gemm_row_panel_fn,
                scratch,
            );
            return true;
        }
        PrimeGemmRoute::ScalarByte => {
            #[cfg(any(test, feature = "test-support"))]
            record_executed_prime_gemm_route(PrimeGemmRoute::ScalarByte);
        }
        _ => return false,
    }
    #[cfg(test)]
    crate::field::matrix::record_gemm_observation(|o| o.byte_register_block = Some(false));
    fp_small_gemm_row_panel::<P, false, 1, M>(
        choice,
        a,
        right,
        (m, k, n),
        out,
        1,
        gf2_kernels_simd::fp_small::gemm_row_panel_scalar,
        scratch,
    );
    true
}

// Rounds the budgeted width down to whole column groups. Below one group it
// keeps the budget itself, at least one column, since the kernels take any width.
fn byte_row_panel_width(cols: usize, group: usize, n: usize) -> usize {
    let cols = if cols >= group {
        cols / group * group
    } else {
        cols.max(1)
    };
    cols.min(n)
}

// Matches the shared left loads in the AVX2 row-panel kernel.
#[cfg(any(feature = "simd", feature = "test-support"))]
const FP_SMALL_AVX2_COLUMN_GROUP: usize = 4;

/// One base product over `Fp<P, M>`.
#[cfg(all(feature = "parallel", not(verify_lean)))]
type BaseProduct<'a, const P: u64, M> = crate::field::panel_gemm::PanelProduct<'a, Fp<P, M>>;

/// [`FiniteField::CONCURRENT_PANEL_PRODUCTS`] of `Fp<P, M>`. Small-prime
/// byte lanes can share the pool across the combined rows of all products.
#[cfg(all(feature = "parallel", not(verify_lean)))]
pub(super) fn fp_base_products<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    products: &mut [BaseProduct<'_, P, M>],
    record_observations: bool,
    parts: Option<&mut [crate::field::panel_gemm::ProductParts]>,
) -> Vec<FieldMatrix<Fp<P, M>>> {
    #[cfg(feature = "simd")]
    if let Some((residues, grain)) = staged_batch::<P, M>(choice, products) {
        #[cfg(any(test, feature = "test-support"))]
        let (m, k, n) = (
            products[0].left.rows(),
            products[0].left.cols(),
            products[0].right.cols(),
        );
        let (results, _tasks) = fp_small_staged_sweep::<P, M>(products, parts, &residues, grain);
        #[cfg(any(test, feature = "test-support"))]
        if record_observations {
            let route = prime_gemm_select::<P>(choice, m, k, n);
            record_executed_prime_gemm_route(route);
            crate::field::matrix::record_gemm_observation(|observation| {
                #[cfg(test)]
                if route == PrimeGemmRoute::ScalarByte {
                    observation.byte_register_block = Some(false);
                }
                observation.base_row_tasks = Some(_tasks);
                observation.base_task_rows = Some(grain);
            });
        }
        return results;
    }
    crate::field::panel_gemm::parallel_base_products_dispatch(
        choice,
        products,
        record_observations,
        parts,
    )
}

/// The byte residues and rows per task of a staged batch, or `None` unless
/// the pairs share their inner and output widths, all take one byte
/// row-panel kernel and call for a row split.
#[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
fn staged_batch<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    products: &[BaseProduct<'_, P, M>],
) -> Option<(crate::field::panel_gemm::CompactResidues<Fp<P, M>>, usize)> {
    use crate::field::panel_gemm::PanelProduct;
    let first = products.first()?;
    let (k, n) = (first.left.cols(), first.right.cols());
    let residues = fp_compact_residues::<P, M>(choice, first.left.rows(), k, n)?;
    let mut rows = 0;
    for PanelProduct { left, right, .. } in products {
        if left.cols() != k || right.shape() != (k, n) {
            return None;
        }
        // One lane width names one kernel.
        if fp_compact_residues::<P, M>(choice, left.rows(), k, n)?.lane_width != residues.lane_width
        {
            return None;
        }
        rows += left.rows();
    }
    let requested = crate::field::matrix::forced_gemm_task_rows();
    let grain = staged_row_grain(
        products.len(),
        rows,
        (k, n),
        requested,
        choice.byte_prime_batch,
    )?;
    Some((residues, grain))
}

/// A nested batch uses its own share of the pool for both scheduling
/// and the row grain.
#[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
fn staged_row_grain(
    products: usize,
    rows: usize,
    (k, n): (usize, usize),
    requested: Option<std::num::NonZeroUsize>,
    route: crate::reference::BytePrimeBatch,
) -> Option<usize> {
    use crate::reference::BytePrimeBatch;
    let workers = crate::field::panel_gemm::base_product_workers();
    if workers <= 1 || route == BytePrimeBatch::Products {
        return None;
    }
    let grain = match requested {
        Some(grain) if crate::field::panel_gemm::in_parallel_base_batch() => {
            grain.get().max(rows.div_ceil(workers))
        }
        Some(grain) => grain.get(),
        None if route == BytePrimeBatch::SplitRows => rows.div_ceil(workers),
        None => {
            let floor = tuning::host_caches()
                .l2
                .div_ceil(k.saturating_mul(n))
                .max(1);
            // Balancing a partial last wave needs room to split at least one product.
            let chunks = rows / floor;
            if chunks <= products || products.is_multiple_of(workers) {
                return None;
            }
            rows.div_ceil(chunks.min(workers))
        }
    };
    (grain < rows).then_some(grain)
}

/// Encodes the operands of every product concurrently, then sweeps the
/// concatenated output rows through the serial kernel's L2 column blocks.
/// A result takes the storage offered for it. The others take owned operands
/// with capacity for any result, which nothing reads once they are encoded,
/// and fresh storage last. Returns the results and the number of row tasks.
#[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
fn fp_small_staged_sweep<const P: u64, M: ResourceMarker>(
    products: &mut [BaseProduct<'_, P, M>],
    parts: Option<&mut [crate::field::panel_gemm::ProductParts]>,
    residues: &crate::field::panel_gemm::CompactResidues<Fp<P, M>>,
    grain: usize,
) -> (Vec<FieldMatrix<Fp<P, M>>>, usize) {
    use crate::field::matrix::map_pool_tasks;
    use crate::field::panel_gemm::{with_base_batch, with_prime_gemm_part};
    use rayon::prelude::*;
    use std::borrow::Cow;

    let count = products.len();
    let (k, n) = (products[0].left.cols(), products[0].right.cols());
    let rows: Vec<_> = products.iter().map(|p| p.left.rows()).collect();
    let cells = n * rows.iter().max().expect("a staged batch has products");
    let holds_result = |operand: &mut Cow<'_, FieldMatrix<Fp<P, M>>>| match operand {
        Cow::Owned(plane) => plane.holds(cells),
        Cow::Borrowed(_) => false,
    };
    let mut spent = products
        .iter_mut()
        .flat_map(|p| [&mut p.left, &mut p.right])
        .map(|operand| usize::from(holds_result(operand)))
        .sum::<usize>();
    let fresh: Vec<_> = products
        .iter_mut()
        .zip(&rows)
        .map(|(product, &rows)| {
            product.out.take_if(|out| !out.holds(rows * n));
            let waits = product.out.is_none() && spent > 0;
            spent -= usize::from(waits);
            product.out.is_none() && !waits
        })
        .collect();
    // Workers fill, and so first touch, the results that need fresh storage.
    let encode = |product: &mut BaseProduct<'_, P, M>,
                  fresh: bool,
                  [left, right, _]: &mut [&mut [u8]; 3]| {
        (residues.encode_left)(product.left.as_data_slice(), left);
        (residues.encode_right)(residues.choice, product.right.as_data_slice(), k, n, right);
        if fresh {
            product.out = Some(FieldMatrix::new(product.left.rows(), n, Fp::new(0)));
        }
    };
    let sweep = |buffers: Vec<[&mut [u8]; 3]>, products: &mut [BaseProduct<'_, P, M>]| {
        let offered: Vec<_> = products.iter_mut().map(|p| p.out.take()).collect();
        let mut spent = products
            .iter_mut()
            .flat_map(|p| [&mut p.left, &mut p.right])
            .filter_map(|operand| {
                holds_result(operand)
                    .then(|| std::mem::replace(operand.to_mut(), FieldMatrix::empty_scratch()))
            });
        let mut results: Vec<_> = offered
            .into_iter()
            .map(|out| out.unwrap_or_else(|| spent.next().expect("a spent operand per result")))
            .collect();
        let mut operands = Vec::with_capacity(count);
        let mut segments = Vec::with_capacity(count);
        for (([left, right, raw], out), &rows) in buffers.into_iter().zip(&mut results).zip(&rows) {
            operands.push((&*left, &*right));
            segments.push(RowSegment {
                rows,
                out: out.overwrite_cells(rows, n, || Fp::new(0)),
                raw,
            });
        }
        let tasks = gemm_row_tasks(grain, &mut segments, |product, start, out, dest| {
            let rows = dest.len() / n;
            let (left, right) = operands[product];
            let left = &left[start * k..(start + rows) * k];
            (residues.multiply)(residues.choice, left, right, (rows, k, n), dest);
            unpack_small_prime_storage(out, dest);
        });
        (results, tasks)
    };
    if let Some(parts) = parts {
        assert_eq!(parts.len(), count, "one lent part per product");
        let tasks = products.par_iter_mut().zip(parts.par_iter_mut()).zip(fresh);
        let buffers = map_pool_tasks(tasks, |((product, parts), fresh)| {
            let scratch =
                with_base_batch(false, 1, move || lent_gemm_buffers::<P, M>(parts.fields()));
            let mut buffers = scratch.byte_panels(product.left.rows(), k, n, 1);
            encode(product, fresh, &mut buffers);
            buffers
        });
        return sweep(buffers, products);
    }
    // Move the submitter's part out of its thread-local slot for the sweep.
    // A sibling running here during a pool wait can use a fresh part.
    with_prime_gemm_part::<PrimeGemmScratch, _>(Some(Default::default()), |part| {
        with_gemm_buffers::<P, M, _>(part, |scratch| {
            let [mut left, mut right, mut dest] =
                scratch.byte_panels(rows.iter().sum(), k, n, count);
            let buffers: Vec<_> = rows
                .iter()
                .map(|rows| {
                    [
                        left.split_off_mut(..rows * k).unwrap(),
                        right.split_off_mut(..n * k).unwrap(),
                        dest.split_off_mut(..rows * n).unwrap(),
                    ]
                })
                .collect();
            let tasks = products.par_iter_mut().zip(buffers).zip(fresh);
            let buffers = map_pool_tasks(tasks, |((product, mut buffers), fresh)| {
                encode(product, fresh, &mut buffers);
                buffers
            });
            sweep(buffers, products)
        })
    })
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fp_small_gemm_row_panel<
    const P: u64,
    const CANONICAL: bool,
    const COLUMN_GROUP: usize,
    M: ResourceMarker,
>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    right: RightOperand<'_, Fp<P, M>>,
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    lanes: usize,
    row_panel: impl Fn(&[u8], &[u8], usize, usize, u8, &mut [u8]),
    scratch: Loan<'_>,
) {
    let kernel = |left: &[u8], bt: &[u8], dest: &mut [u8]| {
        byte_row_panels::<COLUMN_GROUP>(choice, left, bt, (m, k, n), P as u8, &row_panel, dest);
    };
    fp_small_gemm_bytes::<P, CANONICAL, M>(
        choice,
        a,
        right,
        (m, k, n),
        out,
        lanes,
        kernel,
        scratch,
    );
}

/// `dest ← left · btᵀ` for row-major `m × k` and `n × k` byte residues below
/// `p`, one row panel per output row and column block. A column block holds
/// half the private L2 in right bytes, whole column groups of the kernel.
fn byte_row_panels<const COLUMN_GROUP: usize>(
    choice: crate::reference::Routes,
    left: &[u8],
    bt: &[u8],
    (m, k, n): (usize, usize, usize),
    p: u8,
    row_panel: impl Fn(&[u8], &[u8], usize, usize, u8, &mut [u8]),
    dest: &mut [u8],
) {
    if m == 0 || n == 0 {
        return;
    }
    let cols = choice.byte_panels.value().unwrap_or_else(|| {
        (crate::tuning::host_caches().l2 / 2)
            .checked_div(k)
            .unwrap_or(n)
    });
    let block_cols = byte_row_panel_width(cols, COLUMN_GROUP, n);
    #[cfg(test)]
    crate::field::matrix::record_gemm_observation(|o| o.byte_panel_cols = Some(block_cols));
    for j0 in (0..n).step_by(block_cols) {
        let jb = block_cols.min(n - j0);
        let j1 = j0 + jb;
        let bt_block = &bt[j0 * k..j1 * k];
        for i in 0..m {
            row_panel(
                &left[i * k..(i + 1) * k],
                bt_block,
                k,
                jb,
                p,
                &mut dest[i * n + j0..i * n + j1],
            );
        }
    }
}

/// The byte residues of the row-panel product [`fp_small_try_gemm`] selects
/// for an `m × k` by `k × n` product, or `None` when it selects another arm
/// or declines. Left operands keep their storage residues and right operands
/// take canonical residues, so products and their sums carry the storage
/// scale of the field.
#[cfg(not(verify_lean))]
pub(crate) fn fp_compact_residues<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> Option<crate::field::panel_gemm::CompactResidues<Fp<P, M>>> {
    if !fp_small_enabled::<P>() || m == 0 || k == 0 || n == 0 {
        return None;
    }
    use crate::field::panel_gemm::CompactMultiply as Multiply;
    type EncodeRight<const P: u64, M> =
        fn(crate::reference::Routes, &[Fp<P, M>], usize, usize, &mut [u8]);
    let scalar: (Multiply, EncodeRight<P, M>, usize) = (
        compact_scalar_product::<P>,
        compact_encode_right::<P, 1, M>,
        1,
    );
    #[cfg(feature = "simd")]
    let (multiply, encode_right, lane_width) = match prime_gemm_select::<P>(choice, m, k, n) {
        PrimeGemmRoute::ByteLaneBaseline => {
            const LANES: usize = PrimeGemmRoute::ByteLaneBaseline.lane_width();
            (
                compact_vector_product::<P> as Multiply,
                compact_encode_right::<P, LANES, M> as EncodeRight<P, M>,
                LANES,
            )
        }
        PrimeGemmRoute::ScalarByte => scalar,
        _ => return None,
    };
    #[cfg(not(feature = "simd"))]
    let (multiply, encode_right, lane_width) = if packed_scalar_byte_gemm(choice) {
        scalar
    } else {
        return None;
    };
    Some(crate::field::panel_gemm::CompactResidues {
        choice,
        modulus: P as u8,
        lane_width,
        residue: |x| x.value() as u8,
        encode_left: |values, bytes| pack_small_prime_storage(bytes, values),
        encode_right,
        multiply,
        buffers: compact_buffers::<P, M>,
        decode: |sums, values| {
            for (dst, &sum) in values.iter_mut().zip(sums) {
                *dst = Fp::<P, M>::from_raw_storage(u64::from(sum) % P);
            }
        },
    })
}

/// Runs `f` on the compact buffers of the thread's prime GEMM store, or on
/// fresh ones while that is in use.
#[cfg(not(verify_lean))]
fn compact_buffers<const P: u64, M: ResourceMarker>(
    f: &mut dyn FnMut(&mut Vec<u8>, &mut Vec<u16>),
) {
    <Fp<P, M> as crate::field::FiniteField>::with_gemm_scratch(|part| {
        with_gemm_buffers::<P, M, _>(part, |scratch| {
            let (bytes, sums) = &mut scratch.compact;
            f(bytes, sums);
        });
    });
}

#[cfg(not(verify_lean))]
fn compact_encode_right<const P: u64, const LANES: usize, M: ResourceMarker>(
    choice: crate::reference::Routes,
    values: &[Fp<P, M>],
    k: usize,
    n: usize,
    bytes: &mut [u8],
) {
    let from_mont = small_prime_byte_conversion::<P, M>().map(|t| &*t.from_mont);
    RightOperand::RowMajor(values).pack(choice, bytes, k, n, from_mont, LANES);
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn compact_vector_product<const P: u64>(
    choice: crate::reference::Routes,
    left: &[u8],
    bt: &[u8],
    shape: (usize, usize, usize),
    dest: &mut [u8],
) {
    let fns = crate::simd::maybe_fp_small().expect("selected byte-lane kernel");
    byte_row_panels::<FP_SMALL_AVX2_COLUMN_GROUP>(
        choice,
        left,
        bt,
        shape,
        P as u8,
        fns.gemm_row_panel_fn,
        dest,
    );
}

#[cfg(not(verify_lean))]
fn compact_scalar_product<const P: u64>(
    choice: crate::reference::Routes,
    left: &[u8],
    bt: &[u8],
    shape: (usize, usize, usize),
    dest: &mut [u8],
) {
    byte_row_panels::<1>(
        choice,
        left,
        bt,
        shape,
        P as u8,
        gf2_kernels_simd::fp_small::gemm_row_panel_scalar,
        dest,
    );
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fp_small_gemm_bytes<const P: u64, const CANONICAL: bool, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    right: RightOperand<'_, Fp<P, M>>,
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    lanes: usize,
    kernel: impl FnOnce(&[u8], &[u8], &mut [u8]),
    scratch: Loan<'_>,
) {
    with_gemm_buffers::<P, M, _>(scratch, |scratch| {
        let [a_u8, bt_u8, out_u8] = scratch.byte_panels(m, k, n, 1);
        let tables = small_prime_byte_conversion::<P, M>();
        let canonical = tables.filter(|_| CANONICAL);

        // For a'_i = a_i R mod P and canonical b_i, Σ a'_i b_i ≡
        // R Σ a_i b_i (mod P), the output's Montgomery storage.
        // Both operands stay below P, preserving the reduction bounds.
        if let Some(tables) = canonical {
            pack_small_prime_canonical(a_u8, a, &tables.from_mont);
        } else {
            pack_small_prime_storage(a_u8, a);
        }
        right.pack(choice, bt_u8, k, n, tables.map(|t| &*t.from_mont), lanes);
        kernel(a_u8, bt_u8, out_u8);

        if let Some(tables) = canonical {
            for (slot, &byte) in out.iter_mut().zip(out_u8.iter()) {
                *slot = Fp::<P, M>::from_raw_storage(tables.to_mont[byte as usize]);
            }
        } else {
            unpack_small_prime_storage(out, out_u8);
        }
    });
}

/// Runs the production Montgomery byte GEMM with a supplied row-panel kernel
/// and its column group.
///
/// # Panics
///
/// Panics if `P` is outside `3..=251`, `COLUMN_GROUP` is zero, or the slices
/// do not match the row-major `m × k`, transposed `n × k` and output `m × n` shapes.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn montgomery_byte_lane_gemm_with<const P: u64, const COLUMN_GROUP: usize>(
    routes: crate::reference::Routes,
    a: &[Fp<P>],
    b_t: &[Fp<P>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P>],
    row_panel: impl Fn(&[u8], &[u8], usize, usize, u8, &mut [u8]),
) {
    assert!(fp_small_enabled::<P>());
    assert!(COLUMN_GROUP > 0);
    assert_eq!(m.checked_mul(k), Some(a.len()));
    assert_eq!(n.checked_mul(k), Some(b_t.len()));
    assert_eq!(m.checked_mul(n), Some(out.len()));
    <Fp<P> as crate::field::FiniteField>::with_gemm_scratch(|scratch| {
        fp_small_gemm_row_panel::<P, false, COLUMN_GROUP, _>(
            routes,
            a,
            RightOperand::Transposed(b_t),
            (m, k, n),
            out,
            1,
            row_panel,
            scratch,
        );
    });
}

/// Runs byte-lane GEMM with both operands in canonical bytes under the
/// selected row-panel width. Returns `false`
/// when the byte-lane kernel is unavailable or the prime is outside `3..=251`.
/// Detects the kernel even when production SIMD dispatch is disabled.
///
/// # Panics
///
/// Panics if the row-major `a`, `b_t` or `out` slices do not match the supplied
/// `m × k`, `n × k` and `m × n` shapes, respectively.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn try_canonical_byte_lane_gemm<const P: u64>(
    routes: crate::reference::Routes,
    a: &[Fp<P>],
    b_t: &[Fp<P>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P>],
) -> bool {
    assert_eq!(m.checked_mul(k), Some(a.len()));
    assert_eq!(n.checked_mul(k), Some(b_t.len()));
    assert_eq!(m.checked_mul(n), Some(out.len()));
    let Some(fns) = gf2_kernels_simd::fp_small::detect().filter(|_| fp_small_enabled::<P>()) else {
        return false;
    };
    <Fp<P> as crate::field::FiniteField>::with_gemm_scratch(|scratch| {
        fp_small_gemm_row_panel::<P, true, FP_SMALL_AVX2_COLUMN_GROUP, _>(
            routes,
            a,
            RightOperand::Transposed(b_t),
            (m, k, n),
            out,
            1,
            fns.gemm_row_panel_fn,
            scratch,
        );
    });
    true
}

/// Sparse-times-dense whole-matmat dispatcher for `Fp<P>`.
///
/// Packs `b` once into a canonical-byte (`P ≤ 251`) or canonical-u16
/// (`P ∈ (251, 65535]`) buffer and hands the whole product to the AVX2 SpMM
/// entry, which checks the column indices once and sweeps the sparse rows.
/// Returns `false` when `P` is outside the supported range, when the `simd`
/// feature is disabled, or when AVX2 is unavailable; the caller then falls
/// back to the generic Wide-accumulator scatter path in
/// `SpFieldMatrix::matmat`.
#[cfg(feature = "simd")]
pub(crate) fn fp_try_spmm<const P: u64, M: ResourceMarker>(
    (row_ptr, cols, values): (&[usize], &[usize], &[Fp<P, M>]),
    b: &[Fp<P, M>],
    n: usize,
    out: &mut [Fp<P, M>],
    strips: crate::reference::RowStrips,
) -> bool {
    debug_assert_eq!(cols.len(), values.len());
    debug_assert_eq!(out.len(), row_ptr.len().saturating_sub(1) * n);
    if out.is_empty() {
        return true;
    }
    macro_rules! product {
        ($word:ty, $kernel:expr) => {{
            let kernel = $kernel;
            let word = |x: &Fp<P, M>| x.value() as $word;
            let b = strips
                .encode(b, 1, 0, || (), |(), x| Some(word(x)))
                .expect("a prime residue fits its kernel word");
            let sums = |ptr: &[usize], entries: std::ops::Range<usize>, cells: &mut [Fp<P, M>]| {
                let words: Vec<$word> = values[entries.clone()].iter().map(word).collect();
                let mut sums = vec![0; cells.len()];
                kernel(ptr, &cols[entries], &words, &b, n, P as $word, &mut sums);
                for (cell, &sum) in cells.iter_mut().zip(sums.iter()) {
                    *cell = Fp::new(u64::from(sum));
                }
            };
            // Both kernels multiply 16 columns at once, widening bytes first.
            const AVX2_LANES: usize = 32 / size_of::<u16>();
            let units = n.div_ceil(AVX2_LANES);
            if let Some(plan) = strips.plan_rows(row_ptr, units) {
                plan.fill(n, out, |rows, cells| {
                    let entries = row_ptr[rows.start]..row_ptr[rows.end];
                    let ptr: Vec<_> = row_ptr[rows.start..=rows.end]
                        .iter()
                        .map(|end| end - entries.start)
                        .collect();
                    sums(&ptr, entries, cells);
                    true
                });
            } else {
                sums(row_ptr, 0..values.len(), out);
            }
            return true;
        }};
    }
    if fp_small_enabled::<P>() {
        let Some(fns) = crate::simd::maybe_fp_small() else {
            return false;
        };
        product!(u8, fns.spmm_fn);
    }
    if fp_medium_eligible::<P>() {
        let Some(fns) = crate::simd::maybe_fp_medium() else {
            return false;
        };
        product!(u16, fns.spmm_fn);
    }
    false
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_try_spmm<const P: u64, M: ResourceMarker>(
    _csr: (&[usize], &[usize], &[Fp<P, M>]),
    _b: &[Fp<P, M>],
    _n: usize,
    _out: &mut [Fp<P, M>],
    _strips: crate::reference::RowStrips,
) -> bool {
    false
}

#[cfg(feature = "simd")]
#[inline]
fn fp_generic_enabled<const P: u64>() -> bool {
    // Generic Montgomery covers all eligible primes EXCEPT the ones owned
    // by specialised kernels:
    //   * `P = 65537` → Fp65537 Fermat-prime kernel (`fp65537_*_vec`).
    //   * `P <= 251` → small-prime byte-lane Barrett kernel
    //     (`fp_small_*_vec`).
    //   * `P ∈ (251, 65536)` → medium-prime u16 Barrett kernel
    //     (`fp_medium_*_vec`).
    //   * specialised-storage primes (Mersenne `n ≥ 31`, Proth `n ≥ 24`)
    //     keep canonical storage and bypass the Montgomery layer entirely.
    P > 2
        && P <= (1u64 << 63)
        && P != 65537
        && P > 251
        && !(P >= 252 && P < 65536)
        && !use_specialized_storage(P)
}

#[cfg(feature = "simd")]
#[inline]
fn fp_generic_pack<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u64> {
    xs.iter().map(|x| x.raw_storage()).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fp_generic_unpack<const P: u64, M: ResourceMarker>(xs: &[u64]) -> Vec<Fp<P, M>> {
    xs.iter()
        .map(|&x| Fp::<P, M>::from_raw_storage(x))
        .collect()
}

#[cfg(feature = "simd")]
fn fp_generic_try_mul_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_generic_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_generic()?;
    let n = a.len();
    let a_u64 = fp_generic_pack::<P, M>(a);
    let b_u64 = fp_generic_pack::<P, M>(b);
    let mut out = vec![0u64; n];
    (fns.batch_mul_fn)(&a_u64, &b_u64, P, MontConsts::<P>::P_INV, &mut out);
    Some(fp_generic_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_generic_try_add_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_generic_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_generic()?;
    let n = a.len();
    let a_u64 = fp_generic_pack::<P, M>(a);
    let b_u64 = fp_generic_pack::<P, M>(b);
    let mut out = vec![0u64; n];
    (fns.batch_add_fn)(&a_u64, &b_u64, P, &mut out);
    Some(fp_generic_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_generic_try_sub_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_generic_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_generic()?;
    let n = a.len();
    let a_u64 = fp_generic_pack::<P, M>(a);
    let b_u64 = fp_generic_pack::<P, M>(b);
    let mut out = vec![0u64; n];
    (fns.batch_sub_fn)(&a_u64, &b_u64, P, &mut out);
    Some(fp_generic_unpack::<P, M>(&out))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_generic_try_mul_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_generic_try_add_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_generic_try_sub_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

/// Packs a slice of `Fp<P>` where `P == 65537` into canonical `Vec<u32>`.
///
/// For `P = 65537`, Montgomery storage equals the canonical value because
/// `R = 2^64 ≡ 1 (mod P)`, so `raw_storage()` is used directly.
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp65537_pack<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u32> {
    debug_assert_eq!(P, 65537, "fp65537_pack: P must be 65537");
    xs.iter().map(|x| x.raw_storage() as u32).collect()
}

/// The inverse of [`fp65537_pack`]; every value in `xs` is `< 65537`.
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp65537_unpack<const P: u64, M: ResourceMarker>(xs: &[u32]) -> Vec<Fp<P, M>> {
    debug_assert_eq!(P, 65537, "fp65537_unpack: P must be 65537");
    xs.iter()
        .map(|&x| Fp::<P, M>::from_raw_storage(x as u64))
        .collect()
}

#[cfg(feature = "simd")]
fn fp65537_try_mul_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    let fns = crate::simd::maybe_fp65537()?;
    let n = a.len();
    let a_u32 = fp65537_pack::<P, M>(a);
    let b_u32 = fp65537_pack::<P, M>(b);
    let mut out = vec![0u32; n];
    (fns.batch_mul_fn)(&a_u32, &b_u32, &mut out);
    Some(fp65537_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp65537_try_add_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    let fns = crate::simd::maybe_fp65537()?;
    let n = a.len();
    let a_u32 = fp65537_pack::<P, M>(a);
    let b_u32 = fp65537_pack::<P, M>(b);
    let mut out = vec![0u32; n];
    (fns.batch_add_fn)(&a_u32, &b_u32, &mut out);
    Some(fp65537_unpack::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp65537_try_sub_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    let fns = crate::simd::maybe_fp65537()?;
    let n = a.len();
    let a_u32 = fp65537_pack::<P, M>(a);
    let b_u32 = fp65537_pack::<P, M>(b);
    let mut out = vec![0u32; n];
    (fns.batch_sub_fn)(&a_u32, &b_u32, &mut out);
    Some(fp65537_unpack::<P, M>(&out))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp65537_try_mul_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp65537_try_add_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp65537_try_sub_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

// The kernel operates on **canonical** u16 values. Add/sub are linear in the
// Montgomery storage form (`aR + bR = (a+b)R`), so for those we pack/unpack
// via raw_storage and avoid the REDC round-trip. Multiplication is not
// linear in storage form, so we round-trip through `value()` / `Fp::new` to
// expose canonical residues to the Barrett kernel.

#[cfg(feature = "simd")]
#[inline]
const fn fp_medium_eligible<const P: u64>() -> bool {
    P >= 252 && P < 65536
}

/// Primes above the u16 lanes whose centred residues fit `i32`: the packed
/// matvec's exact f64 route.
#[cfg(feature = "simd")]
const fn fp_word_eligible<const P: u64>() -> bool {
    P >= 65536 && P < 1 << 32
}

/// Whether `x` enters the exact f64 matvec as one plane: products of two
/// centred residues, below `p²/4`, accumulate exactly in binary64 when
/// `p² < 2^52`. Larger primes split `x` into two signed 16-bit digits.
#[cfg(feature = "simd")]
const fn fp_word_one_plane<const P: u64>() -> bool {
    P < 1 << ((f64::MANTISSA_DIGITS - 1) / 2)
}

#[cfg(feature = "simd")]
const fn fp_word_plane_count<const P: u64>() -> usize {
    if fp_word_one_plane::<P>() {
        1
    } else {
        2
    }
}

/// The residue `s` of `[0, P)` as the centred integer in `[-(P-1)/2, (P-1)/2]`.
#[cfg(feature = "simd")]
#[inline]
fn fp_word_centred<const P: u64>(s: u64) -> i32 {
    (if s > P / 2 {
        s as i64 - P as i64
    } else {
        s as i64
    }) as i32
}

#[cfg(feature = "simd")]
#[inline]
fn fp_medium_pack_canonical<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u16> {
    debug_assert!(
        fp_medium_eligible::<P>(),
        "fp_medium_pack_canonical: P out of range"
    );
    xs.iter().map(|x| x.value() as u16).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fp_medium_unpack_canonical<const P: u64, M: ResourceMarker>(xs: &[u16]) -> Vec<Fp<P, M>> {
    debug_assert!(
        fp_medium_eligible::<P>(),
        "fp_medium_unpack_canonical: P out of range"
    );
    xs.iter().map(|&x| Fp::<P, M>::new(x as u64)).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fp_medium_pack_raw<const P: u64, M: ResourceMarker>(xs: &[Fp<P, M>]) -> Vec<u16> {
    // Storage-domain pack: Montgomery residues are in `[0, P) ⊆ [0, 2^16)`,
    // so a `u64 → u16` truncation is exact.
    debug_assert!(
        fp_medium_eligible::<P>(),
        "fp_medium_pack_raw: P out of range"
    );
    xs.iter().map(|x| x.raw_storage() as u16).collect()
}

#[cfg(feature = "simd")]
#[inline]
fn fp_medium_unpack_raw<const P: u64, M: ResourceMarker>(xs: &[u16]) -> Vec<Fp<P, M>> {
    debug_assert!(
        fp_medium_eligible::<P>(),
        "fp_medium_unpack_raw: P out of range"
    );
    xs.iter()
        .map(|&x| Fp::<P, M>::from_raw_storage(x as u64))
        .collect()
}

#[cfg(feature = "simd")]
fn fp_medium_try_mul_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium()?;
    let n = a.len();
    let a_u16 = fp_medium_pack_canonical::<P, M>(a);
    let b_u16 = fp_medium_pack_canonical::<P, M>(b);
    let mut out = vec![0u16; n];
    let p16 = P as u16;
    let m32 = gf2_kernels_simd::fp_medium::barrett_m32(p16);
    (fns.batch_mul_fn)(&a_u16, &b_u16, p16, m32, &mut out);
    Some(fp_medium_unpack_canonical::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_medium_try_add_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium()?;
    let n = a.len();
    let a_u16 = fp_medium_pack_raw::<P, M>(a);
    let b_u16 = fp_medium_pack_raw::<P, M>(b);
    let mut out = vec![0u16; n];
    (fns.batch_add_fn)(&a_u16, &b_u16, P as u16, &mut out);
    Some(fp_medium_unpack_raw::<P, M>(&out))
}

#[cfg(feature = "simd")]
fn fp_medium_try_sub_vec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium()?;
    let n = a.len();
    let a_u16 = fp_medium_pack_raw::<P, M>(a);
    let b_u16 = fp_medium_pack_raw::<P, M>(b);
    let mut out = vec![0u16; n];
    (fns.batch_sub_fn)(&a_u16, &b_u16, P as u16, &mut out);
    Some(fp_medium_unpack_raw::<P, M>(&out))
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_medium_try_mul_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_medium_try_add_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
fn fp_medium_try_sub_vec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
) -> Option<Vec<Fp<P, M>>> {
    None
}

/// SIMD batch dot product `Σ a[i] · b[i]` for `Fp<P>` with
/// `P ∈ (251, 65536)`; `None` when the prime is ineligible or the kernel
/// is unavailable.
///
/// Operates on Montgomery raw storage. Storage words are in
/// `[0, P) ⊆ [0, 2^16)`, so packing is a `u64 → u16` truncation. The
/// kernel computes
///
/// ```text
///   total = Σ raw(aᵢ) · raw(bᵢ)   (in u64, exact for n < 2^32)
/// ```
///
/// reduced modulo `P`, which is congruent to `R² · Σ aᵢbᵢ (mod P)` (see
/// `Fp::mul_product_sum_wide` for the representation proof). One
/// Montgomery REDC then recovers `R · Σ aᵢbᵢ (mod P)`, the storage form of
/// the dot product, matching `Fp::reduce_product_sum_wide` on the scalar
/// path.
#[cfg(feature = "simd")]
pub(crate) fn fp_medium_try_dot_product<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b: &[Fp<P, M>],
    scratch_a: &mut Vec<u16>,
    scratch_b: &mut Vec<u16>,
) -> Option<Fp<P, M>> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium()?;

    scratch_a.clear();
    scratch_b.clear();
    scratch_a.extend(a.iter().map(|x| x.raw_storage() as u16));
    scratch_b.extend(b.iter().map(|y| y.raw_storage() as u16));

    let r2_sum_mod_p = (fns.batch_dot_fn)(scratch_a, scratch_b, P as u16) as u64;
    let r_sum_mod_p = super::montgomery::redc::<P>(r2_sum_mod_p as u128);
    Some(Fp::<P, M>::from_raw_storage(r_sum_mod_p))
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_medium_try_dot_product<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _b: &[Fp<P, M>],
    _scratch_a: &mut Vec<u16>,
    _scratch_b: &mut Vec<u16>,
) -> Option<Fp<P, M>> {
    None
}

/// GEMM helper: packs `Fp<P>` Montgomery raw storage as `u16` for
/// [`fp_medium_try_dot_packed`]. Returns `None` when the medium-prime fast
/// path is unavailable.
#[cfg(feature = "simd")]
pub(crate) fn fp_medium_try_pack_u16<const P: u64, M: ResourceMarker>(
    xs: &[Fp<P, M>],
    out: &mut Vec<u16>,
) -> Option<()> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    crate::simd::maybe_fp_medium()?;
    out.clear();
    out.extend(xs.iter().map(|x| x.raw_storage() as u16));
    Some(())
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_medium_try_pack_u16<const P: u64, M: ResourceMarker>(
    _xs: &[Fp<P, M>],
    _out: &mut Vec<u16>,
) -> Option<()> {
    None
}

/// GEMM helper: [`fp_medium_try_dot_product`] on u16 raw-storage slices
/// pre-packed by [`fp_medium_try_pack_u16`].
#[cfg(feature = "simd")]
pub(crate) fn fp_medium_try_dot_packed<const P: u64, M: ResourceMarker>(
    a_packed: &[u16],
    b_packed: &[u16],
) -> Option<Fp<P, M>> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium()?;
    let r2_sum_mod_p = (fns.batch_dot_fn)(a_packed, b_packed, P as u16) as u64;
    let r_sum_mod_p = super::montgomery::redc::<P>(r2_sum_mod_p as u128);
    Some(Fp::<P, M>::from_raw_storage(r_sum_mod_p))
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_medium_try_dot_packed<const P: u64, M: ResourceMarker>(
    _a_packed: &[u16],
    _b_packed: &[u16],
) -> Option<Fp<P, M>> {
    None
}

/// Minimum output width, in columns, at which `select_f64_path` prefers the
/// f64-FMA cascade for medium-prime products and Schur updates. A fixed
/// value under the owner's exception to the structural and caller-override
/// clauses of `@/inv/structural-performance-defaults` (`@/issue/767f5dda`).
#[cfg(feature = "simd")]
pub(crate) const F64_MIN_COLS: usize = 4 * gf2_kernels_simd::fp_medium_ple::KC_U16;

/// Per-(P, m, k, n) f64-cascade selector for medium primes.
///
/// Returns `true` when the f64-FMA cascade is the default arm for this
/// size: `n` reaches [`F64_MIN_COLS`].
#[cfg(feature = "simd")]
#[inline]
const fn select_f64_path<const P: u64>(_m: usize, _k: usize, n: usize) -> bool {
    P > 251 && P < 65536 && n >= F64_MIN_COLS
}

/// The arm the prime-field GEMM dispatchers run for one cell.
#[cfg(feature = "simd")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrimeGemmRoute {
    /// The f64-FMA cascade in `fp_medium_f64_try_gemm`.
    F64Cascade,
    /// GF(251) integer panel for admitted skinny outputs.
    U8Panel,
    /// Candidate C's byte-lane row-panel kernel, the small-prime baseline.
    ByteLaneBaseline,
    /// Portable bounded dot products on the byte-lane packing, the automatic
    /// route without a vector byte kernel.
    ScalarByte,
    /// The u16 panel kernel, the medium-prime baseline.
    U16Panel,
    /// Exact binary64 products of the reported number of balanced Montgomery digits.
    Digits(usize),
    /// AVX2 Mersenne31 product using row-major packed strips.
    Mersenne31RowMajor,
    /// AVX2 Mersenne31 per-cell dot products against the transposed right operand.
    Mersenne31Dot,
    /// The observed dispatchers defer to the caller's fallback.
    Deferred,
}

#[cfg(feature = "simd")]
impl PrimeGemmRoute {
    /// Elements per 32-byte AVX2 vector in the arm's inner kernel: `f64`
    /// for the f64 cascade, bytes for the
    /// vector byte-lane arms, `u16` for the u16 panel, `u32` for Mersenne31,
    /// and one lane for scalar work.
    #[must_use]
    pub const fn lane_width(self) -> usize {
        match self {
            Self::F64Cascade | Self::Digits(_) => 32 / 8,
            Self::U8Panel | Self::ByteLaneBaseline => 32,
            Self::U16Panel => 32 / 2,
            Self::Mersenne31RowMajor | Self::Mersenne31Dot => M31_GEMM_STRIP,
            Self::Deferred | Self::ScalarByte => 1,
        }
    }
}

#[inline]
fn packed_scalar_byte_gemm(choice: crate::reference::Routes) -> bool {
    choice.byte_prime_kernel == crate::reference::BytePrimeKernel::Automatic
}

#[cfg(all(feature = "simd", test))]
thread_local! {
    static FORCE_SCALAR_BYTE_GEMM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "simd")]
#[inline]
fn byte_gemm_vectors_enabled() -> bool {
    #[cfg(test)]
    {
        !FORCE_SCALAR_BYTE_GEMM.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
static FORCED_GF251_GEMM_ROUTE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Forces the ordinary GF(251) GEMM route for the whole process; `None`
/// restores automatic selection.
///
/// Route tests use it. Runtime tuning profiles carry no GF(251) route. A
/// forced route applies to nonempty products whose kernel is available and
/// otherwise falls back to the byte-lane baseline. It also declines the fused
/// GF(251) f32 Schur update, which then subtracts an ordinary product.
///
/// # Panics
///
/// Panics unless `route` is `None`, [`PrimeGemmRoute::U8Panel`] or
/// [`PrimeGemmRoute::ByteLaneBaseline`].
#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
pub fn force_gf251_gemm_route(route: Option<PrimeGemmRoute>) {
    let code = match route {
        None => 0,
        Some(PrimeGemmRoute::U8Panel) => 1,
        Some(PrimeGemmRoute::ByteLaneBaseline) => 2,
        Some(route) => panic!("GF(251) GEMM cannot force {route:?}"),
    };
    FORCED_GF251_GEMM_ROUTE.store(code, std::sync::atomic::Ordering::Relaxed);
}

/// The route `force_gf251_gemm_route` set, or `None` without `test-support`.
#[cfg(feature = "simd")]
#[inline]
fn forced_gf251_gemm_route() -> Option<PrimeGemmRoute> {
    #[cfg(any(test, feature = "test-support"))]
    {
        match FORCED_GF251_GEMM_ROUTE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Some(PrimeGemmRoute::U8Panel),
            2 => Some(PrimeGemmRoute::ByteLaneBaseline),
            _ => None,
        }
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        None
    }
}

#[cfg(feature = "simd")]
#[inline]
fn scalar_byte_gemm_route(choice: crate::reference::Routes) -> PrimeGemmRoute {
    if packed_scalar_byte_gemm(choice) {
        PrimeGemmRoute::ScalarByte
    } else {
        PrimeGemmRoute::Deferred
    }
}

/// Selects the prime-field GEMM arm for `Fp<P, M>` at output shape `m × n`
/// with inner dimension `k`.
///
/// Automatic GF(251) products take byte lanes, or the integer panel on
/// admitted skinny outputs. The f64 cascade window uses a
/// compile-time bound. An unavailable kernel falls through to the
/// corresponding integer baseline. Byte primes without a vector byte kernel
/// use packed scalar dots unless `choice` forces the register block.
#[cfg(feature = "simd")]
#[must_use]
pub(crate) fn prime_gemm_select<const P: u64>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> PrimeGemmRoute {
    if m == 0 || k == 0 || n == 0 {
        return PrimeGemmRoute::Deferred;
    }

    if fp_small_enabled::<P>() {
        if !byte_gemm_vectors_enabled() {
            return scalar_byte_gemm_route(choice);
        }
        if P == 251 {
            let panel = match forced_gf251_gemm_route() {
                Some(route) => route == PrimeGemmRoute::U8Panel,
                None => skinny_panel::admitted((m, k, n), crate::tuning::skinny_output(choice)),
            };
            if panel && skinny_panel::fits(k, n) && crate::simd::maybe_fp_small_panel().is_some() {
                return PrimeGemmRoute::U8Panel;
            }
        }
        return if crate::simd::maybe_fp_small().is_some() {
            PrimeGemmRoute::ByteLaneBaseline
        } else {
            scalar_byte_gemm_route(choice)
        };
    }

    if fp_medium_eligible::<P>() {
        if select_f64_path::<P>(m, k, n) && crate::simd::maybe_fp_medium_f64().is_some() {
            return PrimeGemmRoute::F64Cascade;
        }
        return if crate::simd::maybe_fp_medium().is_some() {
            PrimeGemmRoute::U16Panel
        } else {
            PrimeGemmRoute::Deferred
        };
    }

    PrimeGemmRoute::Deferred
}

#[cfg(feature = "simd")]
pub(crate) fn prime_gemm_route_dispatch<const P: u64>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> PrimeGemmRoute {
    #[cfg(not(verify_lean))]
    if m > 0 && k > 0 && n > 0 && fp_m31_gemm_classical_available::<P>() {
        return if m31_gemm_plan(choice, (m, k, n)).is_some() {
            PrimeGemmRoute::Mersenne31RowMajor
        } else {
            PrimeGemmRoute::Mersenne31Dot
        };
    }
    let route = prime_gemm_select::<P>(choice, m, k, n);
    #[cfg(not(verify_lean))]
    if route == PrimeGemmRoute::Deferred {
        if let Some(plan) = super::block_gemm::digit_plan::<P>(choice, m, k, n) {
            return plan.route();
        }
    }
    route
}

/// The f32 depth: the k-axis chunk of one packed f32 Schur pass for byte
/// primes. It is fixed at [`gf2_kernels_simd::fp_small_f32::K_CHUNK_CAP`]
/// under the owner's exception to the structural and caller-override clauses
/// of `@/inv/structural-performance-defaults` (`@/issue/767f5dda`).
#[cfg(all(feature = "simd", not(verify_lean)))]
const F32_DEPTH: usize = gf2_kernels_simd::fp_small_f32::K_CHUNK_CAP;

#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
static FORCED_F32_DEPTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Forces the f32 depth of byte-prime Schur updates for the whole process;
/// `None` restores the fixed depth. Each pass still stops at the f32
/// exactness bound.
///
/// Depth tests use it. Runtime tuning profiles carry no f32 depth.
#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
pub fn force_f32_depth(depth: Option<std::num::NonZeroUsize>) {
    FORCED_F32_DEPTH.store(
        depth.map_or(0, std::num::NonZeroUsize::get),
        std::sync::atomic::Ordering::Relaxed,
    );
}

#[cfg(all(feature = "simd", not(verify_lean)))]
fn f32_k_chunk_cap() -> usize {
    #[cfg(any(test, feature = "test-support"))]
    {
        match FORCED_F32_DEPTH.load(std::sync::atomic::Ordering::Relaxed) {
            0 => F32_DEPTH,
            forced => forced,
        }
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        F32_DEPTH
    }
}

#[cfg(feature = "simd")]
pub(crate) fn f64_k_chunk_cap() -> usize {
    crate::tuning::active().prime_route().f64_k_chunk_cap()
}

/// Records the k-axis steps one kernel pass of a prime-field cascade
/// accumulates and, for a consumer that packs per depth, the steps it packed
/// together. [`crate::field::matrix::GemmObservation::prime_depth`] and
/// [`crate::field::matrix::GemmObservation::prime_packed_depth`] report the
/// maxima.
#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
#[inline]
pub(crate) fn record_prime_depth(executed: usize, packed: Option<usize>) {
    crate::field::matrix::record_gemm_observation(|observation| {
        observation.prime_depth = observation.prime_depth.max(Some(executed));
        observation.prime_packed_depth = observation.prime_packed_depth.max(packed);
    });
}

/// Reports the k-axis chunk cap the dispatchers pass to the kernel of
/// `route`: `prime_route.f64_k_chunk_cap` of the active
/// [`crate::tuning::CoreTuning`] for the f64 cascade, `None` for an arm whose
/// kernel takes no cap.
///
/// The dispatcher reads the same selector, so the reported cap is the one the
/// kernel receives.
#[cfg(feature = "simd")]
#[must_use]
pub fn prime_gemm_k_chunk_cap(route: PrimeGemmRoute) -> Option<usize> {
    match route {
        PrimeGemmRoute::F64Cascade => Some(crate::tuning::active().prime_route().f64_k_chunk_cap()),
        PrimeGemmRoute::U8Panel
        | PrimeGemmRoute::ByteLaneBaseline
        | PrimeGemmRoute::ScalarByte
        | PrimeGemmRoute::U16Panel
        | PrimeGemmRoute::Digits(_)
        | PrimeGemmRoute::Mersenne31RowMajor
        | PrimeGemmRoute::Mersenne31Dot
        | PrimeGemmRoute::Deferred => None,
    }
}

/// Records `route` as the arm the running dispatcher chose, at its
/// kernel-invocation site, so a test can compare the executed arm of
/// [`crate::field::matrix::observe_gemm`] against [`crate::reference::prime_gemm_route`]'s
/// report for the same cell rather than trusting that the two agree.
#[cfg(all(feature = "simd", any(test, feature = "test-support")))]
#[inline]
pub(super) fn record_executed_prime_gemm_route(route: PrimeGemmRoute) {
    crate::field::matrix::record_gemm_observation(|observation| {
        observation.prime_route = Some(route);
    });
}

/// GEMM helper: whole-GEMM path for medium-prime `Fp<P>` with
/// `P ∈ (251, 65535]`; runs the arm [`prime_gemm_select`] names.
///
/// The u16 panel arm packs both operands as Montgomery raw u16. The panel
/// kernel computes `(Σ a_pack[i,t] * b_pack[j,t]) mod p`, which for raw
/// inputs is `R² · Σ a_canonical b_canonical mod p`; one REDC per output
/// cell maps `R² · x → R · x = Mont(x)`. The f64 cascade arm is
/// [`fp_medium_f64_try_gemm`].
///
/// Returns `true` when a kernel ran (and `out` is populated); `false` when
/// the field is out of range, a dimension is zero, the `simd` feature is
/// disabled, or AVX2 detection failed.
#[cfg(feature = "simd")]
pub(crate) fn fp_medium_try_gemm_panel<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    debug_assert_eq!(a.len(), m * k, "fp_medium_try_gemm_panel: a shape");
    debug_assert_eq!(b_t.len(), n * k, "fp_medium_try_gemm_panel: b_t shape");
    debug_assert_eq!(out.len(), m * n, "fp_medium_try_gemm_panel: out shape");

    // Arm selection belongs to `prime_gemm_select` alone; see the small-prime
    // dispatcher for the shape of this match.
    match prime_gemm_select::<P>(choice, m, k, n) {
        PrimeGemmRoute::F64Cascade => {
            #[cfg(any(test, feature = "test-support"))]
            record_executed_prime_gemm_route(PrimeGemmRoute::F64Cascade);
            fp_medium_f64_try_gemm::<P, M>(a, b_t, m, k, n, out, scratch)
        }

        PrimeGemmRoute::U16Panel => {
            #[cfg(any(test, feature = "test-support"))]
            record_executed_prime_gemm_route(PrimeGemmRoute::U16Panel);
            let Some(fns) = crate::simd::maybe_fp_medium() else {
                return false;
            };

            with_gemm_buffers::<P, M, _>(scratch, |scratch| {
                let [a_u16, bt_u16, out_u16, pack] = &mut scratch.words;
                a_u16.resize(m * k, 0u16);
                bt_u16.resize(n * k, 0u16);
                out_u16.resize(m * n, 0u16);
                for (dst, src) in a_u16.iter_mut().zip(a.iter()) {
                    *dst = src.raw_storage() as u16;
                }
                for (dst, src) in bt_u16.iter_mut().zip(b_t.iter()) {
                    *dst = src.raw_storage() as u16;
                }

                (fns.gemm_panel_fn)(a_u16, bt_u16, m, k, n, P as u16, out_u16, pack);

                for (slot, &word) in out.iter_mut().zip(out_u16.iter()) {
                    let r2_sum = word as u128;
                    let r_sum = super::montgomery::redc::<P>(r2_sum);
                    *slot = Fp::<P, M>::from_raw_storage(r_sum);
                }
                true
            })
        }

        PrimeGemmRoute::U8Panel
        | PrimeGemmRoute::ByteLaneBaseline
        | PrimeGemmRoute::ScalarByte
        | PrimeGemmRoute::Digits(_)
        | PrimeGemmRoute::Mersenne31RowMajor
        | PrimeGemmRoute::Mersenne31Dot
        | PrimeGemmRoute::Deferred => false,
    }
}

/// f64-cascade GEMM helper for medium primes. Pre-packs A and B^T as canonical
/// f64 (via per-element `Fp::value()` REDC), runs the AVX2 + FMA3 dgemm micro-kernel, then re-packs
/// the canonical-u16 output as `Fp::new(u as u64)` per cell.
///
/// Returns `true` when the kernel ran (and `out` is populated); `false`
/// when AVX2 + FMA3 is unavailable at runtime. The caller gates the shape
/// through [`select_f64_path`].
#[cfg(feature = "simd")]
fn fp_medium_f64_try_gemm<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P, M>],
    scratch: Loan<'_>,
) -> bool {
    let Some(fns_f64) = crate::simd::maybe_fp_medium_f64() else {
        return false;
    };
    let k_chunk_cap = f64_k_chunk_cap();
    with_gemm_buffers::<P, M, _>(scratch, |scratch| {
        let [a_f64, bt_f64] = &mut scratch.floats;
        let out_u16 = &mut scratch.words[2];
        a_f64.resize(m * k, 0.0f64);
        bt_f64.resize(n * k, 0.0f64);
        out_u16.resize(m * n, 0u16);

        for (dst, src) in a_f64.iter_mut().zip(a.iter()) {
            *dst = src.value() as f64;
        }
        for (dst, src) in bt_f64.iter_mut().zip(b_t.iter()) {
            *dst = src.value() as f64;
        }

        (fns_f64.batch_gemm_fn)(a_f64, bt_f64, m, k, n, P as u16, k_chunk_cap, out_u16);
        // The kernel reduces after every min(k, cap) steps.
        #[cfg(any(test, feature = "test-support"))]
        record_prime_depth(k_chunk_cap.min(k), None);

        for (slot, &word) in out.iter_mut().zip(out_u16.iter()) {
            *slot = Fp::<P, M>::new(word as u64);
        }
        true
    })
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_medium_try_gemm_panel<const P: u64, M: ResourceMarker>(
    _: crate::reference::Routes,
    _a: &[Fp<P, M>],
    _b_t: &[Fp<P, M>],
    (_m, _k, _n): (usize, usize, usize),
    _out: &mut [Fp<P, M>],
    _scratch: Loan<'_>,
) -> bool {
    false
}

// `fp_try_matvec` packs `A` and `x` per call for `FieldMatrix::matvec`;
// `PackedFpMatrix` packs `A` once and reuses the pack across the matvec
// calls of `cyclic_decomposition` and `wiedemann_minpoly_attempt`.

/// The planes of a word-prime product's vectors and the residues it writes.
#[cfg(feature = "simd")]
type WordBuffers = ([Vec<f64>; 1], [Vec<u32>; 1]);

// The medium-prime matvec shares the GEMM buffers of `PrimeGemmScratch`.
#[cfg(feature = "simd")]
thread_local! {
    /// The byte-prime matvec's packed input and output.
    /// Caller-owned buffers were slower (CORE-11, @/issue/7556f4cf).
    static SMALL_SCRATCH: std::cell::RefCell<ThreadBuffers<[Vec<u8>; 2]>> =
        const { std::cell::RefCell::new(ThreadBuffers::new([Vec::new(), Vec::new()])) };
}

#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) fn release_matvec_scratch() {
    use crate::field::panel_gemm::release_idle;
    release_idle(&SMALL_SCRATCH);
}

/// Allocated bytes in this thread's small-prime input and output buffers.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn matvec_scratch_bytes() -> [usize; 2] {
    #[cfg(not(feature = "simd"))]
    return [0; 2];
    #[cfg(feature = "simd")]
    SMALL_SCRATCH.with_borrow(ThreadBuffers::bytes)
}

// In this opaque module the extraction does not translate the admission.
impl<const P: u64, M: ResourceMarker> Fp<P, M> {
    /// Admission of the optional tables of `P` that a route reads.
    pub(crate) const TABLES: Option<TablePermit> = Resolution::of(M::POLICY).admit(true);
}

/// The small-prime tables of `Fp<P, M>` for `3 ≤ P ≤ 251`, or `None` when
/// its policy prohibits them.
#[inline]
fn small_prime_tables<const P: u64, M: ResourceMarker>() -> Option<&'static SmallPrimeTables> {
    Fp::<P, M>::TABLES.map(|permit| permit.small_prime::<P>())
}

/// No conversion lookup is needed when the storage scale is one.
#[inline]
fn small_prime_byte_conversion<const P: u64, M: ResourceMarker>(
) -> Option<&'static SmallPrimeTables> {
    if const { MontConsts::<P>::R_MOD_P == 1 } {
        None
    } else {
        small_prime_tables::<P, M>()
    }
}

/// Builds the tables of `P` that `Fp<P, M>` admits, for
/// [`FiniteField::prepare_resources`](crate::field::FiniteField::prepare_resources).
/// Medium-prime inverses are built only where a route on this host can read them.
pub(crate) fn prepare_prime_tables<const P: u64, M: ResourceMarker>() {
    if fp_small_enabled::<P>() {
        small_prime_tables::<P, M>();
    }
    #[cfg(feature = "simd")]
    if fp_medium_eligible::<P>() && crate::simd::maybe_fp_medium_ple().is_some() {
        medium_prime_inverses::<P, M>();
    }
}

#[inline]
fn pack_small_prime_storage<const P: u64, M: ResourceMarker>(
    bytes: &mut [u8],
    values: &[Fp<P, M>],
) {
    for (dst, src) in bytes.iter_mut().zip(values) {
        *dst = src.raw_storage() as u8;
    }
}

#[inline]
fn pack_small_prime_canonical<const P: u64, M: ResourceMarker>(
    bytes: &mut [u8],
    values: &[Fp<P, M>],
    from_mont: &[u8; 256],
) {
    for (dst, src) in bytes.iter_mut().zip(values) {
        *dst = from_mont[usize::from(src.raw_storage() as u8)];
    }
}

#[inline]
fn unpack_small_prime_storage<const P: u64, M: ResourceMarker>(
    values: &mut [Fp<P, M>],
    bytes: &[u8],
) {
    for (dst, &src) in values.iter_mut().zip(bytes) {
        *dst = Fp::<P, M>::from_raw_storage(u64::from(src));
    }
}

/// A fixed medium-prime matrix and the transposed operand for a thin block
/// product. The binary64 panel kernel accumulates exact residue products.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) struct MediumBlockProduct {
    matrix: Vec<f64>,
    rhs_t: Vec<f64>,
    inner: usize,
    width: usize,
    prime: u16,
    multiply: gf2_kernels_simd::fp_medium_f64::FpMediumF64GemmFn,
}

#[cfg(all(feature = "simd", not(verify_lean)))]
impl MediumBlockProduct {
    pub(crate) fn pack<F>(
        matrix: &[F],
        inner: usize,
        width: usize,
        coords: &impl crate::field::PresentationCoordinates<F>,
    ) -> Option<Self> {
        let prime = u16::try_from(coords.characteristic()).ok()?;
        if prime <= 251 || coords.degree() != 1 {
            return None;
        }
        let multiply = crate::simd::maybe_fp_medium_f64()?.batch_gemm_fn;
        let matrix = matrix
            .iter()
            .map(|x| coords.encode_u16_unchecked(x).map(f64::from))
            .collect::<Option<_>>()?;
        Some(Self {
            matrix,
            rhs_t: vec![0.0; inner * width],
            inner,
            width,
            prime,
            multiply,
        })
    }

    /// Multiplies the packed matrix by a row-major block of canonical residues.
    pub(crate) fn apply(&mut self, rhs: &[u16], out: &mut [u16]) {
        assert_eq!(rhs.len(), self.rhs_t.len());
        for (c, column) in self.rhs_t.chunks_exact_mut(self.inner).enumerate() {
            for (dst, row) in column.iter_mut().zip(rhs.chunks_exact(self.width)) {
                *dst = f64::from(row[c]);
            }
        }
        (self.multiply)(
            &self.matrix,
            &self.rhs_t,
            self.matrix.len() / self.inner,
            self.inner,
            self.width,
            self.prime,
            f64_k_chunk_cap(),
            out,
        );
        // The kernel reduces after every min(k, cap) steps.
        #[cfg(any(test, feature = "test-support"))]
        record_prime_depth(f64_k_chunk_cap().min(self.inner), None);
    }
}

/// Internal cache that holds a pre-packed copy of an `m × k` `Fp<P>`
/// matrix in the storage-domain byte (`P ≤ 251`) or `u16`
/// (`252 ≤ P < 65536`) layout used by the AVX2 kernels.
#[cfg(feature = "simd")]
pub(crate) enum PackedFpMatrix<const P: u64> {
    /// Small-prime layout — storage-domain bytes, length `m · k`.
    Small {
        data: Vec<u8>,
        m: usize,
        k: usize,
        fns: gf2_kernels_simd::fp_small::SmallPrimeFns,
        tables: Option<&'static SmallPrimeTables>,
    },
    /// Medium-prime layout — storage-domain `u16`s, length `m · k`.
    /// A dot of two storage-domain inputs has scale R². One REDC on the
    /// residue restores the output's Montgomery storage scale R.
    Medium {
        data: Vec<u16>,
        m: usize,
        k: usize,
        fns: &'static gf2_kernels_simd::fp_medium::MediumPrimeFns,
    },
}

#[cfg(feature = "simd")]
impl<const P: u64> std::fmt::Debug for PackedFpMatrix<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackedFpMatrix::Small { m, k, .. } => f
                .debug_struct("PackedFpMatrix::Small")
                .field("P", &P)
                .field("m", m)
                .field("k", k)
                .finish_non_exhaustive(),
            PackedFpMatrix::Medium { m, k, .. } => f
                .debug_struct("PackedFpMatrix::Medium")
                .field("P", &P)
                .field("m", m)
                .field("k", k)
                .finish(),
        }
    }
}

#[cfg(feature = "simd")]
impl<const P: u64> PackedFpMatrix<P> {
    /// Pre-packs an `m × k` row-major `Fp<P>` matrix for the AVX2
    /// matvec kernel. Returns `None` when no fast path is available
    /// (`P` out of range, the `simd` feature off, or AVX2 missing at
    /// runtime).
    pub(crate) fn try_pack<M: ResourceMarker>(
        rows: &[Fp<P, M>],
        m: usize,
        k: usize,
    ) -> Option<Self> {
        debug_assert_eq!(rows.len(), m * k);
        if fp_small_enabled::<P>() {
            let fns = *crate::simd::maybe_fp_small()?;
            let tables = small_prime_byte_conversion::<P, M>();
            let data = rows.iter().map(|x| x.raw_storage() as u8).collect();
            return Some(PackedFpMatrix::Small {
                data,
                m,
                k,
                fns,
                tables,
            });
        }
        if fp_medium_eligible::<P>() {
            let fns = crate::simd::maybe_fp_medium()?;
            let data = rows.iter().map(|x| x.raw_storage() as u16).collect();
            return Some(PackedFpMatrix::Medium { data, m, k, fns });
        }
        None
    }

    /// Computes `y = A · x` using the pre-packed matrix. Writes into
    /// `out` (length `m`).
    pub(crate) fn matvec_packed<M: ResourceMarker>(&self, x: &[Fp<P, M>], out: &mut [Fp<P, M>]) {
        self.matvec_impl::<true, M>(x, out, PackedMatvecRoute::Auto);
    }

    fn matvec_impl<const REUSABLE: bool, M: ResourceMarker>(
        &self,
        x: &[Fp<P, M>],
        out: &mut [Fp<P, M>],
        route: PackedMatvecRoute,
    ) {
        match self {
            PackedFpMatrix::Small {
                data,
                m,
                k,
                fns,
                tables,
            } => {
                debug_assert_eq!(x.len(), *k);
                debug_assert_eq!(out.len(), *m);
                let p_u8 = P as u8;

                with_thread_buffers(&SMALL_SCRATCH, |[x_u8, out_u8]| {
                    x_u8.resize(*k, 0u8);
                    if let Some(tables) = tables {
                        pack_small_prime_canonical(x_u8, x, &tables.from_mont);
                    } else {
                        pack_canonical_bytes(x_u8, x);
                    }
                    out_u8.resize(*m, 0u8);
                    // Canonical x is the kernel's left row. Packed A supplies
                    // the Montgomery factor, so the output is in storage form.
                    (fns.gemm_row_panel_fn)(x_u8, data, *k, *m, p_u8, out_u8);
                    unpack_small_prime_storage(out, out_u8);
                });
            }
            PackedFpMatrix::Medium { data, m, k, fns } => {
                debug_assert_eq!(x.len(), *k);
                debug_assert_eq!(out.len(), *m);
                if !REUSABLE {
                    let packed: Vec<_> = x.iter().map(|v| v.raw_storage() as u16).collect();
                    medium_matvec_dots(data, &packed, out, fns.batch_dot_fn);
                    return;
                }
                with_matvec_buffers(|scratch| {
                    let [packed, _, sums, _] = &mut scratch.words;
                    packed.clear();
                    packed.extend(x.iter().map(|v| v.raw_storage() as u16));
                    let row_panel = match route {
                        PackedMatvecRoute::Auto => {
                            *m >= gf2_kernels_simd::fp_medium::MEDIUM_ROW_PANEL_ROWS
                        }
                        PackedMatvecRoute::PerRow => false,
                        PackedMatvecRoute::RowPanel => true,
                    };
                    if !row_panel {
                        medium_matvec_dots(data, packed, out, fns.batch_dot_fn);
                        return;
                    }
                    sums.resize(*m, 0);
                    (fns.row_panel_fn)(packed, data, P as u16, sums);
                    for (result, &sum) in out.iter_mut().zip(sums.iter()) {
                        *result = medium_matvec_redc(u32::from(sum));
                    }
                });
            }
        }
    }
}

/// Pre-packed `m × k` `Fp<P>` matrix for `65536 ≤ P < 2^32`: storage-domain
/// residues centred into `i32`, length `m · k`. With `x` in canonical form,
/// the residue of each dot is the output's storage form.
#[cfg(feature = "simd")]
pub(crate) struct PackedFpWordMatrix<const P: u64> {
    data: Vec<i32>,
    m: usize,
    k: usize,
    fns: &'static gf2_kernels_simd::fp_medium_f64::FpMediumF64Fns,
    stack_entries: usize,
    /// The buffers of products above [`fp_word_stack_entries`], allocated by
    /// the first such product and reused by the next.
    scratch: std::cell::RefCell<Option<Box<ThreadBuffers<WordBuffers>>>>,
}

/// The entries a word-prime product may hold on the stack, an entry being
/// one residue and its share of every plane. The default uses half the L1 data
/// cache, which leaves the other half to the rows the kernel reads.
#[cfg(feature = "simd")]
fn fp_word_stack_entries<const P: u64>() -> usize {
    let entry = fp_word_plane_count::<P>() * size_of::<f64>() + size_of::<u32>();
    let budget = crate::tuning::active()
        .gemm()
        .word_matvec_stack_bytes()
        .unwrap_or_else(|| crate::tuning::host_caches().l1d / 2);
    budget / entry
}

/// Keep each size in a separate frame so a smaller class or a pack-owned
/// product avoids reserving the largest arrays.
#[cfg(feature = "simd")]
#[inline(never)]
fn fp_word_on_stack<const PLANES: usize, const S: usize, R>(
    (planes, sums): (usize, usize),
    run: impl FnOnce(&mut [f64], &mut [u32]) -> R,
) -> R {
    let (mut plane_entries, mut sum_entries) = ([[0.0; S]; PLANES], [0; S]);
    run(
        &mut plane_entries.as_flattened_mut()[..planes],
        &mut sum_entries[..sums],
    )
}

#[cfg(feature = "simd")]
impl<const P: u64> PackedFpWordMatrix<P> {
    /// Pre-packs a row-major matrix, or `None` outside the word primes or
    /// without the kernels.
    fn try_pack<M: ResourceMarker>(rows: &[Fp<P, M>], m: usize, k: usize) -> Option<Self> {
        if !fp_word_eligible::<P>() {
            return None;
        }
        let fns = crate::simd::maybe_fp_medium_f64()?;
        let data = rows
            .iter()
            .map(|x| fp_word_centred::<P>(x.raw_storage()))
            .collect();
        Some(Self {
            data,
            m,
            k,
            fns,
            stack_entries: fp_word_stack_entries::<P>(),
            scratch: None.into(),
        })
    }

    /// Runs `run` on `planes` plane entries and `sums` residues of unspecified
    /// content: on the stack up to [`fp_word_stack_entries`], else in the
    /// pack's buffers.
    #[inline]
    fn with_buffers<R>(
        &self,
        (planes, sums): (usize, usize),
        run: impl FnOnce(&mut [f64], &mut [u32]) -> R,
    ) -> R {
        let entries = planes.div_ceil(fp_word_plane_count::<P>()).max(sums);
        let limit = self.stack_entries;
        macro_rules! classes {
            ($count:literal: $($class:literal)*) => {
                match entries {
                    $(..=$class if $class <= limit => {
                        fp_word_on_stack::<$count, $class, R>((planes, sums), run)
                    })*
                    _ => self.with_owned_buffers((planes, sums), run),
                }
            };
        }
        if fp_word_one_plane::<P>() {
            classes!(1: 12 24 48 96 192 384 768 1536)
        } else {
            classes!(2: 12 24 48 96 192 384 768 1536)
        }
    }

    /// Lends the pack's buffers under the scratch buffer limit. A product
    /// that finds them in use runs on its own.
    fn with_owned_buffers<R>(
        &self,
        (planes, sums): (usize, usize),
        run: impl FnOnce(&mut [f64], &mut [u32]) -> R,
    ) -> R {
        // Drop the holder after the shared loan trims its buffers, including
        // when the product unwinds.
        struct Holder<'a>(std::cell::RefMut<'a, Option<Box<ThreadBuffers<WordBuffers>>>>);
        impl Drop for Holder<'_> {
            fn drop(&mut self) {
                self.0.take_if(|owned| owned.is_unallocated());
            }
        }

        let mut held = self.scratch.try_borrow_mut().ok().map(Holder);
        let owned = held
            .as_mut()
            .map(|holder| holder.0.get_or_insert_default().as_mut());
        lend_buffers(owned, |([plane_entries], [sum_entries])| {
            // A pack asks for two sizes, so each buffer grows to its need.
            if plane_entries.capacity() < planes {
                *plane_entries = vec![0.0; planes];
            }
            if sum_entries.capacity() < sums {
                *sum_entries = vec![0; sums];
            }
            plane_entries.resize(planes, 0.0);
            sum_entries.resize(sums, 0);
            run(plane_entries, sum_entries)
        })
    }

    /// `out = A · x`. One body serves every storage class.
    #[inline(never)]
    fn product<M: ResourceMarker>(
        &self,
        x: &[Fp<P, M>],
        out: &mut [Fp<P, M>],
        planes: &mut [f64],
        sums: &mut [u32],
    ) {
        fp_word_planes(x, planes);
        (self.fns.matvec_fn)(&self.data, planes, P as u32, sums);
        fp_word_unpack(out, sums);
    }

    /// `out = A · x` and the returned `Aᵀ · w`, with the planes of `x` before
    /// those of `w` and the residues of `out` before those of the transpose.
    #[inline(never)]
    fn fused_product<M: ResourceMarker>(
        &self,
        x: &[Fp<P, M>],
        w: &[Fp<P, M>],
        out: &mut [Fp<P, M>],
        planes: &mut [f64],
        sums: &mut [u32],
    ) -> Vec<Fp<P, M>> {
        let (x_planes, w_planes) = planes.split_at_mut(self.k * fp_word_plane_count::<P>());
        let (sums, sums_t) = sums.split_at_mut(self.m);
        fp_word_planes(x, x_planes);
        fp_word_planes(w, w_planes);
        let p = P as u32;
        (self.fns.matvec_transposed_fn)(&self.data, x_planes, w_planes, p, sums, sums_t);
        fp_word_unpack(out, sums);
        sums_t
            .iter()
            .map(|&s| Fp::from_raw_storage(u64::from(s)))
            .collect()
    }
}

/// Canonical `values`, centred, as the planes of the exact f64 matvec: one
/// plane below `2^26`, else signed 16-bit digits `low + 2^16 high`.
/// `planes` holds [`fp_word_plane_count`] entries per value.
#[cfg(feature = "simd")]
fn fp_word_planes<const P: u64, M: ResourceMarker>(values: &[Fp<P, M>], planes: &mut [f64]) {
    let centred = values.iter().map(|v| {
        // Montgomery storage is already canonical when R is one modulo P.
        let canonical = if const { Fp::<P, M>::new(1).raw_storage() == 1 } {
            v.raw_storage()
        } else {
            v.value()
        };
        fp_word_centred::<P>(canonical)
    });
    if fp_word_one_plane::<P>() {
        for (plane, c) in planes.iter_mut().zip(centred) {
            *plane = f64::from(c);
        }
        return;
    }
    let (low, high) = planes.split_at_mut(values.len());
    for ((lo, hi), c) in low.iter_mut().zip(high).zip(centred) {
        let digit = c as i16;
        *lo = f64::from(digit);
        *hi = ((i64::from(c) - i64::from(digit)) >> 16) as f64;
    }
}

/// Residues of storage-form `A` against canonical vectors are storage words.
#[cfg(feature = "simd")]
fn fp_word_unpack<const P: u64, M: ResourceMarker>(out: &mut [Fp<P, M>], sums: &[u32]) {
    for (result, &sum) in out.iter_mut().zip(sums) {
        *result = Fp::from_raw_storage(u64::from(sum));
    }
}

#[cfg(feature = "simd")]
fn medium_matvec_dots<const P: u64, M: ResourceMarker>(
    rows: &[u16],
    x: &[u16],
    out: &mut [Fp<P, M>],
    dot: gf2_kernels_simd::fp_medium::MediumPrimeBatchDotFn,
) {
    let k = x.len();
    for (r, result) in out.iter_mut().enumerate() {
        *result = medium_matvec_redc(dot(&rows[r * k..(r + 1) * k], x, P as u16));
    }
}

#[cfg(feature = "simd")]
#[inline]
fn medium_matvec_redc<const P: u64, M: ResourceMarker>(sum: u32) -> Fp<P, M> {
    Fp::from_raw_storage(super::montgomery::redc::<P>(u128::from(sum)))
}

#[cfg(feature = "simd")]
impl<const P: u64, M: ResourceMarker> crate::field::matrix::PackedMatvec<Fp<P, M>>
    for PackedFpMatrix<P>
{
    fn matvec(&self, x: &[Fp<P, M>], out: &mut [Fp<P, M>]) {
        self.matvec_packed(x, out);
    }

    fn matvec_with_route(
        &self,
        x: &[Fp<P, M>],
        out: &mut [Fp<P, M>],
        route: PackedMatvecRoute,
    ) -> bool {
        if route == PackedMatvecRoute::PerRow && matches!(self, Self::Small { .. }) {
            return false;
        }
        self.matvec_impl::<true, M>(x, out, route);
        true
    }
}

#[cfg(feature = "simd")]
impl<const P: u64, M: ResourceMarker> crate::field::matrix::PackedMatvec<Fp<P, M>>
    for PackedFpWordMatrix<P>
{
    fn matvec(&self, x: &[Fp<P, M>], out: &mut [Fp<P, M>]) {
        debug_assert_eq!((x.len(), out.len()), (self.k, self.m));
        // The kernel reads `k` from `data.len() / m`.
        if self.m == 0 {
            return;
        }
        // A single column scales directly. Recover the storage residue
        // from its centred representative without building input planes.
        if self.k == 1 {
            let scalar = x[0];
            for (&c, result) in self.data.iter().zip(out) {
                let residue = if c < 0 {
                    i64::from(c) + P as i64
                } else {
                    i64::from(c)
                };
                *result = Fp::<P, M>::from_raw_storage(residue as u64) * scalar;
            }
            return;
        }
        let lens = (self.k * fp_word_plane_count::<P>(), self.m);
        self.with_buffers(lens, |planes, sums| self.product(x, out, planes, sums));
    }

    fn matvec_and_transposed(
        &self,
        x: &[Fp<P, M>],
        w: &[Fp<P, M>],
        out: &mut [Fp<P, M>],
    ) -> Option<Vec<Fp<P, M>>> {
        let (m, k) = (self.m, self.k);
        debug_assert_eq!((x.len(), w.len(), out.len()), (k, m, m));
        let lens = ((m + k) * fp_word_plane_count::<P>(), m + k);
        Some(self.with_buffers(lens, |planes, sums| {
            self.fused_product(x, w, out, planes, sums)
        }))
    }
}

#[cfg(not(feature = "simd"))]
#[derive(Debug)]
#[allow(dead_code)] // No-simd stub; constructed only from feature-gated code paths.
pub(crate) struct PackedFpMatrix<const P: u64>;

#[cfg(not(feature = "simd"))]
#[allow(dead_code)] // No-simd stubs; called only from feature-gated code paths.
impl<const P: u64> PackedFpMatrix<P> {
    pub(crate) fn try_pack<M: ResourceMarker>(
        _rows: &[Fp<P, M>],
        _m: usize,
        _k: usize,
    ) -> Option<Self> {
        None
    }
    pub(crate) fn matvec_packed<M: ResourceMarker>(&self, _x: &[Fp<P, M>], _out: &mut [Fp<P, M>]) {
        unreachable!("PackedFpMatrix::matvec_packed called without simd feature")
    }
}

/// One-shot SIMD matvec for `Fp<P>`. Packs `a` and `x` per call and
/// dispatches to the AVX2 byte-lane (`P ≤ 251`) or u16-lane
/// (`252 ≤ P < 65536`) kernel. Returns `true` on success, `false`
/// when `k == 0`, the field is out of range or the kernel is unavailable.
/// [`PackedFpMatrix`] pays the pack once for repeated calls on the same `a`.
#[cfg(feature = "simd")]
pub(crate) fn fp_try_matvec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    x: &[Fp<P, M>],
    m: usize,
    k: usize,
    out: &mut [Fp<P, M>],
) -> bool {
    debug_assert_eq!(a.len(), m * k);
    debug_assert_eq!(x.len(), k);
    debug_assert_eq!(out.len(), m);
    if k == 0 {
        return false;
    }
    let Some(packed) = PackedFpMatrix::<P>::try_pack(a, m, k) else {
        return false;
    };
    // The packing-inclusive one-shot path uses individual medium-prime dots.
    packed.matvec_impl::<false, M>(x, out, PackedMatvecRoute::PerRow);
    true
}

/// SIMD-accelerated axpy (`y[i] += a · x[i]`) for `Fp<P>` with
/// `3 ≤ P < 65536`. Packs `y`, `x` and a broadcast of `a` to canonical
/// bytes (`P ≤ 251`) or canonical `u16`s (`252 ≤ P < 65536`) and runs the
/// AVX2 `batch_mul` + `batch_add` kernels. Returns `true` when `y` holds
/// the result, `false` to defer to the caller's scalar zip-loop.
#[cfg(feature = "simd")]
pub(crate) fn fp_try_axpy<const P: u64, M: ResourceMarker>(
    y: &mut [Fp<P, M>],
    a: &Fp<P, M>,
    x: &[Fp<P, M>],
) -> bool {
    debug_assert_eq!(y.len(), x.len());
    let n = y.len();
    if n == 0 {
        return true;
    }
    if a.is_zero() {
        return true; // y unchanged
    }
    if fp_small_enabled::<P>() {
        let Some(fns) = crate::simd::maybe_fp_small() else {
            return false;
        };
        let p_u8 = P as u8;
        let a_canon = a.value() as u8;
        let mut y_u8: Vec<u8> = y.iter().map(|v| v.value() as u8).collect();
        let x_u8: Vec<u8> = x.iter().map(|v| v.value() as u8).collect();
        let bcast = vec![a_canon; n];
        let mut tmp = vec![0u8; n];
        (fns.batch_mul_fn)(&bcast, &x_u8, p_u8, &mut tmp);
        let mut new_y = vec![0u8; n];
        (fns.batch_add_fn)(&y_u8, &tmp, p_u8, &mut new_y);
        y_u8 = new_y;
        for (slot, &b) in y.iter_mut().zip(y_u8.iter()) {
            *slot = Fp::<P, M>::new(b as u64);
        }
        return true;
    }
    if fp_medium_eligible::<P>() {
        let Some(fns) = crate::simd::maybe_fp_medium() else {
            return false;
        };
        let p_u16 = P as u16;
        let barrett_m = gf2_kernels_simd::fp_medium::barrett_m32(p_u16);
        let a_canon = a.value() as u16;
        let mut y_u16: Vec<u16> = y.iter().map(|v| v.value() as u16).collect();
        let x_u16: Vec<u16> = x.iter().map(|v| v.value() as u16).collect();
        let bcast = vec![a_canon; n];
        let mut tmp = vec![0u16; n];
        (fns.batch_mul_fn)(&bcast, &x_u16, p_u16, barrett_m, &mut tmp);
        let mut new_y = vec![0u16; n];
        (fns.batch_add_fn)(&y_u16, &tmp, p_u16, &mut new_y);
        y_u16 = new_y;
        for (slot, &w) in y.iter_mut().zip(y_u16.iter()) {
            *slot = Fp::<P, M>::new(w as u64);
        }
        return true;
    }
    false
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_try_axpy<const P: u64, M: ResourceMarker>(
    _y: &mut [Fp<P, M>],
    _a: &Fp<P, M>,
    _x: &[Fp<P, M>],
) -> bool {
    false
}

/// Bind conversion when boxing a handle, so reducing a column or updating
/// a chain never tests the policy inside the loop.
#[cfg(feature = "simd")]
trait ByteConversion {
    fn tables(&self) -> Option<&SmallPrimeTables>;
}

#[cfg(feature = "simd")]
impl ByteConversion for &SmallPrimeTables {
    fn tables(&self) -> Option<&SmallPrimeTables> {
        Some(self)
    }
}

#[cfg(feature = "simd")]
struct ArithmeticBytes;

#[cfg(feature = "simd")]
impl ByteConversion for ArithmeticBytes {
    fn tables(&self) -> Option<&SmallPrimeTables> {
        None
    }
}

/// Cached canonical-form basis used by the cyclic-decomposition
/// reduce loop. Each pivot column is stored once in canonical form
/// (`P ≤ 251`: bytes; `252 ≤ P < 65536`: u16) and reused across all
/// reduce calls.
#[cfg(feature = "simd")]
enum PackedFpBasis<const P: u64, C> {
    Small {
        cols: Vec<Vec<u8>>,
        /// Pre-computed pivot inverses, one per column, indexed in lockstep
        /// with `cols`. `pivot_inv[j] = col_j[pivot_row_j]^{-1} (mod P)`,
        /// canonical byte form.
        pivot_inv: Vec<u8>,
        n: usize,
        conversion: C,
    },
    Medium {
        cols: Vec<Vec<u16>>,
        /// Pre-computed pivot inverses for the medium-prime path,
        /// `pivot_inv[j] = col_j[pivot_row_j]^{-1} (mod P)`, canonical u16.
        pivot_inv: Vec<u16>,
        n: usize,
    },
}

#[cfg(feature = "simd")]
impl<const P: u64, C> PackedFpBasis<P, C> {
    fn small(n: usize, conversion: C) -> Self {
        Self::Small {
            cols: Vec::new(),
            pivot_inv: Vec::new(),
            n,
            conversion,
        }
    }

    /// Appends a column (as `Fp<P>`) by packing into canonical form and
    /// caching the inverse of its pivot entry. The caller guarantees
    /// `col[pivot_row]` is non-zero.
    pub(crate) fn push<M: ResourceMarker>(&mut self, col: &[Fp<P, M>], pivot_row: usize) {
        match self {
            PackedFpBasis::Small {
                cols, pivot_inv, n, ..
            } => {
                debug_assert_eq!(col.len(), *n);
                let packed: Vec<u8> = col.iter().map(|v| v.value() as u8).collect();
                let pivot_canon = packed[pivot_row];
                let inv = Fp::<P, M>::new(pivot_canon as u64)
                    .inv()
                    .expect("PackedFpBasis::push: pivot must be non-zero")
                    .value() as u8;
                cols.push(packed);
                pivot_inv.push(inv);
            }
            PackedFpBasis::Medium { cols, pivot_inv, n } => {
                debug_assert_eq!(col.len(), *n);
                let packed: Vec<u16> = col.iter().map(|v| v.value() as u16).collect();
                let pivot_canon = packed[pivot_row];
                let inv = Fp::<P, M>::new(pivot_canon as u64)
                    .inv()
                    .expect("PackedFpBasis::push: pivot must be non-zero")
                    .value() as u16;
                cols.push(packed);
                pivot_inv.push(inv);
            }
        }
    }
}

/// Packed `reduce` for the cyclic-decomposition basis sweep. Computes
/// `(residual, coeffs) = v − Σ coeffs[j] · basis[j]` where `coeffs[j]
/// = v[pivot_row[j]] / basis[j][pivot_row[j]]`. Operates entirely in
/// canonical form (bytes for `P ≤ 251`, u16 for `252 ≤ P < 65536`).
///
/// Returns the residual (re-packed to `Fp<P>` storage) and the coefficient
/// vector.
#[cfg(feature = "simd")]
fn fp_reduce_packed<const P: u64, M: ResourceMarker>(
    v: &[Fp<P, M>],
    basis: &PackedFpBasis<P, impl ByteConversion>,
    pivot_row_of_col: &[usize],
) -> (Vec<Fp<P, M>>, Vec<Fp<P, M>>) {
    let n = v.len();
    let basis_len = pivot_row_of_col.len();
    match basis {
        PackedFpBasis::Small {
            cols,
            pivot_inv,
            conversion,
            ..
        } => {
            let fns = crate::simd::maybe_fp_small().expect("PackedFpBasis::Small requires AVX2");
            let p_u8 = P as u8;
            let (mut residual, to_mont, barrett_mu) = match conversion.tables() {
                Some(tables) => {
                    let from_mont = &*tables.from_mont;
                    let to_mont = tables.to_mont.as_slice();
                    let barrett_mu = tables.barrett_mu;
                    let residual: Vec<u8> = v
                        .iter()
                        .map(|x| from_mont[usize::from(x.raw_storage() as u8)])
                        .collect();
                    (residual, Some(to_mont), barrett_mu)
                }
                None => (
                    fp_small_pack(v),
                    None,
                    gf2_kernels_simd::fp_small::barrett_mu_u16(p_u8),
                ),
            };
            let decode = |byte: u8| match to_mont {
                Some(table) => Fp::<P, M>::from_raw_storage(table[byte as usize]),
                None => Fp::<P, M>::new(u64::from(byte)),
            };
            let mut coeffs: Vec<Fp<P, M>> = vec![Fp::<P, M>::new(0); basis_len];
            for (j, col) in cols.iter().enumerate() {
                let r = pivot_row_of_col[j];
                let v_at_r = residual[r];
                if v_at_r == 0 {
                    continue;
                }
                let factor = ((v_at_r as u32 * pivot_inv[j] as u32) % P as u32) as u8;
                // In place: residual := (residual − factor · col) mod p.
                (fns.sub_scaled_fn)(&mut residual, col, factor, p_u8, barrett_mu);
                coeffs[j] = decode(factor);
            }
            let unpacked: Vec<Fp<P, M>> = residual.iter().map(|&b| decode(b)).collect();
            (unpacked, coeffs)
        }
        PackedFpBasis::Medium {
            cols, pivot_inv, ..
        } => {
            let fns = crate::simd::maybe_fp_medium().expect("PackedFpBasis::Medium requires AVX2");
            let p_u16 = P as u16;
            let barrett_m = gf2_kernels_simd::fp_medium::barrett_m32(p_u16);
            let mut residual: Vec<u16> = v.iter().map(|x| x.value() as u16).collect();
            let mut coeffs: Vec<Fp<P, M>> = vec![Fp::<P, M>::new(0); basis_len];
            let mut bcast: Vec<u16> = vec![0u16; n];
            let mut tmp: Vec<u16> = vec![0u16; n];
            let mut new_residual: Vec<u16> = vec![0u16; n];
            for (j, col) in cols.iter().enumerate() {
                let r = pivot_row_of_col[j];
                let v_at_r = residual[r];
                if v_at_r == 0 {
                    continue;
                }
                let factor = ((v_at_r as u64 * pivot_inv[j] as u64) % P) as u16;
                bcast.iter_mut().for_each(|s| *s = factor);
                (fns.batch_mul_fn)(&bcast, col, p_u16, barrett_m, &mut tmp);
                (fns.batch_sub_fn)(&residual, &tmp, p_u16, &mut new_residual);
                std::mem::swap(&mut residual, &mut new_residual);
                coeffs[j] = Fp::<P, M>::new(factor as u64);
            }
            let unpacked: Vec<Fp<P, M>> = residual
                .iter()
                .map(|&w| Fp::<P, M>::new(w as u64))
                .collect();
            (unpacked, coeffs)
        }
    }
}

#[cfg(feature = "simd")]
impl<const P: u64, M: ResourceMarker, C: ByteConversion>
    crate::field::matrix::BasisReducer<Fp<P, M>> for PackedFpBasis<P, C>
{
    fn push_col(&mut self, col: &[Fp<P, M>]) {
        let pivot_row = col
            .iter()
            .position(|v| !v.is_zero())
            .expect("PackedFpBasis::push_col: column must have a non-zero entry");
        self.push(col, pivot_row);
    }

    /// Skips the linear pivot scan of `push_col`.
    fn push_col_with_pivot_row(&mut self, col: &[Fp<P, M>], pivot_row: usize) {
        self.push(col, pivot_row);
    }

    fn reduce(&self, v: &[Fp<P, M>], pivot_row_of_col: &[usize]) -> (Vec<Fp<P, M>>, Vec<Fp<P, M>>) {
        fp_reduce_packed::<P, M>(v, self, pivot_row_of_col)
    }

    fn len(&self) -> usize {
        match self {
            PackedFpBasis::Small { cols, .. } => cols.len(),
            PackedFpBasis::Medium { cols, .. } => cols.len(),
        }
    }
}

#[cfg(feature = "simd")]
pub(crate) fn fp_try_make_basis_reducer<const P: u64, M: ResourceMarker>(
    n: usize,
) -> Option<Box<dyn crate::field::matrix::BasisReducer<Fp<P, M>>>> {
    if fp_small_enabled::<P>() {
        crate::simd::maybe_fp_small()?;
        return Some(match small_prime_tables::<P, M>() {
            Some(tables) => Box::new(PackedFpBasis::<P, _>::small(n, tables)),
            None => Box::new(PackedFpBasis::<P, _>::small(n, ArithmeticBytes)),
        });
    }
    if fp_medium_eligible::<P>() {
        crate::simd::maybe_fp_medium()?;
        return Some(Box::new(PackedFpBasis::<P, ArithmeticBytes>::Medium {
            cols: Vec::new(),
            pivot_inv: Vec::new(),
            n,
        }));
    }
    None
}

#[cfg(not(feature = "simd"))]
pub(crate) fn fp_try_make_basis_reducer<const P: u64, M: ResourceMarker>(
    _n: usize,
) -> Option<Box<dyn crate::field::matrix::BasisReducer<Fp<P, M>>>> {
    None
}

/// Pre-packs the `m × k` matrix `a` and returns it as a boxed
/// [`crate::field::matrix::PackedMatvec`] handle. Returns `None` for
/// fields without a SIMD fast path.
#[cfg(feature = "simd")]
pub(crate) fn fp_try_prepack_matvec<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    m: usize,
    k: usize,
) -> Option<Box<dyn crate::field::matrix::PackedMatvec<Fp<P, M>>>> {
    if let Some(packed) = PackedFpMatrix::<P>::try_pack(a, m, k) {
        return Some(Box::new(packed));
    }
    Some(Box::new(PackedFpWordMatrix::<P>::try_pack(a, m, k)?))
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_try_prepack_matvec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _m: usize,
    _k: usize,
) -> Option<Box<dyn crate::field::matrix::PackedMatvec<Fp<P, M>>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_try_matvec<const P: u64, M: ResourceMarker>(
    _a: &[Fp<P, M>],
    _x: &[Fp<P, M>],
    _m: usize,
    _k: usize,
    _out: &mut [Fp<P, M>],
) -> bool {
    false
}

// Each chain polynomial of degree `d` is stored as a `Vec<u8>` of length
// `d + 1` in ascending-degree order (coeffs[i] = coeff of x^i), with all
// entries in `[0, P)`.  The Krylov-step update
//
//     next[d] = x · chain[d-1]  −  Σ_j α_j · chain[j]
//
// prepends a zero byte, then applies one fused `sub_scaled` per non-zero
// α_j. `finish_buf` converts the bytes back to `FieldPoly<Fp<P>>` via
// `Fp::new`.

/// Packed canonical-byte chain-polynomial store for small primes (`P ≤ 251`),
/// used by `cyclic_decomposition`.
///
/// Each `sub_scaled_into` call is one fused AVX2 kernel call
/// (`fns.sub_scaled_fn`, semantics `buf := (buf − α·chain_j) mod p`), `O(d)`
/// in the current chain length `d`; the polynomial bookkeeping for one
/// Krylov block of length `d` is `O(d²)`.
#[cfg(feature = "simd")]
struct PackedFpChainPolys<C> {
    /// Stored coefficients for each chain polynomial, in canonical bytes,
    /// ascending-degree order.  `polys[j]` has length `j + 1` (degree `j`).
    polys: Vec<Vec<u8>>,
    conversion: C,
}

#[cfg(feature = "simd")]
impl<const P: u64, M: ResourceMarker, C: ByteConversion>
    crate::field::matrix::ChainPolyArith<Fp<P, M>> for PackedFpChainPolys<C>
{
    fn push_one(&mut self) {
        self.polys.push(vec![1u8]);
    }

    fn shift_x_last_into(&self, buf: &mut Vec<u8>) {
        // x · p(x) prepends a zero coefficient.
        let last = self.polys.last().expect("shift_x_last_into: empty chain");
        let new_len = last.len() + 1;
        buf.resize(new_len, 0u8);
        buf[1..new_len].copy_from_slice(last);
        buf[0] = 0;
    }

    fn sub_scaled_into(&mut self, buf: &mut Vec<u8>, alpha: &Fp<P, M>, j: usize) {
        let (alpha_val, mu) = match self.conversion.tables() {
            Some(t) => (t.from_mont[alpha.raw_storage() as usize], t.barrett_mu),
            None => (
                canonical_byte(*alpha),
                gf2_kernels_simd::fp_small::barrett_mu_u16(P as u8),
            ),
        };
        if alpha_val == 0 {
            return;
        }
        let fns = crate::simd::maybe_fp_small()
            .expect("PackedFpChainPolys::sub_scaled_into requires AVX2");
        let chain_j = &self.polys[j];
        debug_assert!(
            buf.len() >= chain_j.len(),
            "sub_scaled_into: buf len {} < chain_j len {}",
            buf.len(),
            chain_j.len()
        );
        // In place: buf[..cj_len] := (buf − α · chain_j) mod p.
        (fns.sub_scaled_fn)(&mut buf[..], chain_j, alpha_val, P as u8, mu);
    }

    fn push_buf(&mut self, buf: &[u8]) {
        self.polys.push(buf.to_vec());
    }

    fn finish_buf(&self, buf: &[u8], zero: &Fp<P, M>) -> crate::field::poly::FieldPoly<Fp<P, M>> {
        let coeffs: Vec<Fp<P, M>> = buf.iter().map(|&b| Fp::<P, M>::new(b as u64)).collect();
        let _ = zero;
        crate::field::poly::FieldPoly::new(coeffs)
    }

    fn alloc_buf(&self, max_deg: usize) -> Vec<u8> {
        vec![0u8; max_deg + 1]
    }

    fn len(&self) -> usize {
        self.polys.len()
    }
}

/// Returns a boxed [`crate::field::matrix::ChainPolyArith`] for
/// `Fp<P>` with `P ≤ 251` and AVX2 available, or `None` otherwise.
#[cfg(feature = "simd")]
pub(crate) fn fp_try_make_chain_poly_arith<const P: u64, M: ResourceMarker>(
    _n: usize,
) -> Option<Box<dyn crate::field::matrix::ChainPolyArith<Fp<P, M>>>> {
    if !fp_chain_poly_arith_available::<P>() {
        return None;
    }
    let polys = Vec::new();
    Some(match small_prime_tables::<P, M>() {
        Some(conversion) => Box::new(PackedFpChainPolys { polys, conversion }),
        None => Box::new(PackedFpChainPolys {
            polys,
            conversion: ArithmeticBytes,
        }),
    })
}

/// Non-allocating availability probe for [`fp_try_make_chain_poly_arith`].
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp_chain_poly_arith_available<const P: u64>() -> bool {
    fp_small_enabled::<P>() && crate::simd::maybe_fp_small().is_some()
}

/// Non-allocating availability probe for
/// [`fp_small_try_gemm_classical`] and [`fp_medium_try_gemm_panel`].
///
/// Byte primes use a detected vector kernel or the portable packed kernel
/// when selected. Medium primes require the detected u16 kernel.
#[inline]
pub(crate) fn fp_small_gemm_classical_available<const P: u64>(
    choice: crate::reference::Routes,
) -> bool {
    if fp_small_enabled::<P>() {
        #[cfg(feature = "simd")]
        if byte_gemm_vectors_enabled() && crate::simd::maybe_fp_small().is_some() {
            return true;
        }
        return packed_scalar_byte_gemm(choice);
    }
    #[cfg(feature = "simd")]
    if fp_medium_eligible::<P>() {
        return crate::simd::maybe_fp_medium().is_some();
    }
    false
}

/// Panelized PLE base-case fast path for `Fp<P>`. Medium primes
/// (`P ∈ (251, 65536)`) take [`fp_try_ple_panel_base_medium`].
///
/// For `P <= 251`, operates on the column window `[col_lo, col_hi)` of the
/// parent row-major matrix storage:
///   1. Packs the window into a canonical-byte scratch buffer (one
///      `from_mont` table lookup per cell).
///   2. Invokes the unsafe AVX2 kernel via
///      `crate::simd::maybe_fp_small_ple()`.
///   3. Propagates the kernel's row swaps to cells **outside** the
///      window (the kernel only touched the window's panel bytes).
///   4. Updates the caller-supplied `perm` and `pivot_cols` based on
///      the kernel's local result.
///   5. Unpacks the canonical-byte scratch back into Montgomery
///      storage in the parent matrix.
///
/// Returns `Some(rank)` on success; `None` when the kernel declined
/// (e.g. `P >= 65536`, the `simd` feature disabled, AVX2 unavailable at
/// runtime). The caller falls back to `ple_base_direct` in this case.
/// The buffers come from `scratch`, the caller's elimination workspace, or
/// are allocated for this call when it is `None`.
#[cfg(all(feature = "simd", not(verify_lean)))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn fp_try_ple_panel_base<const P: u64, M: ResourceMarker>(
    matrix: &mut [Fp<P, M>],
    parent_cols: usize,
    m: usize,
    col_lo: usize,
    col_hi: usize,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> Option<usize> {
    let mut own = None;
    let scratch = match scratch {
        Some(part) => &mut part.get::<FpScratch<P, M>>().panel,
        None => own.insert(PanelScratch::default()),
    };
    if fp_medium_eligible::<P>() {
        return fp_try_ple_panel_base_medium::<P, M>(
            matrix,
            parent_cols,
            m,
            col_lo,
            col_hi,
            perm,
            pivot_cols,
            scratch,
        );
    }
    if !fp_small_enabled::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_small_ple()?;
    debug_assert_eq!(
        matrix.len(),
        m * parent_cols,
        "fp_try_ple_panel_base: matrix shape"
    );
    debug_assert_eq!(perm.len(), m, "fp_try_ple_panel_base: perm length");
    debug_assert!(
        col_lo <= col_hi && col_hi <= parent_cols,
        "fp_try_ple_panel_base: col window out of bounds"
    );

    let win = col_hi - col_lo;
    if m == 0 || win == 0 {
        return Some(0);
    }

    let p_u8 = P as u8;
    let tables = small_prime_tables::<P, M>()?;
    let from_mont = tables.from_mont.as_slice();
    let to_mont = tables.to_mont.as_slice();
    let inv_table = tables.inv_table.as_slice();

    // Row slices, not per-cell pushes and indexing: per-cell forms through
    // the lent buffers cost extra loads and stores per cell.
    let mut window = std::mem::take(&mut scratch.bytes);
    window.clear();
    window.reserve(m * win);
    for r in 0..m {
        let row_base = r * parent_cols + col_lo;
        window.extend(matrix[row_base..row_base + win].iter().map(|cell| {
            let raw = cell.raw_storage() as usize;
            debug_assert!(raw < from_mont.len());
            from_mont[raw]
        }));
    }

    let PanelScratch {
        row_perm,
        pivot_cols: pivot_cols_local,
        ..
    } = scratch;
    row_perm.clear();
    row_perm.extend(0..m);
    pivot_cols_local.clear();
    pivot_cols_local.reserve(win.min(m));

    // The safe wrapper enters an `unsafe` block only after `detect`
    // confirmed AVX2 at runtime; the canonical-byte preconditions are
    // upheld by the `from_mont` pack above.
    let rank = (fns.ple_panel_base_fn)(
        &mut window,
        m,
        win,
        p_u8,
        inv_table,
        row_perm,
        pivot_cols_local,
    );

    // The kernel permuted only the window; `row_perm[k]` is the original
    // index of the row now at position `k`.
    apply_row_perm_outside_window::<P, M>(matrix, parent_cols, m, col_lo, col_hi, scratch);

    apply_perm_indices(perm, &scratch.row_perm, &mut scratch.indices);

    debug_assert_eq!(window.len(), m * win);
    for (r, cells) in window.chunks_exact(win).enumerate() {
        let row_base = r * parent_cols + col_lo;
        for (dst, &canon) in matrix[row_base..row_base + win].iter_mut().zip(cells) {
            debug_assert!((canon as usize) < to_mont.len());
            *dst = Fp::<P, M>::from_raw_storage(to_mont[canon as usize]);
        }
    }
    scratch.bytes = window;

    for off in &scratch.pivot_cols {
        pivot_cols.push(col_lo + off);
    }

    Some(rank)
}

#[cfg(not(all(feature = "simd", not(verify_lean))))]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn fp_try_ple_panel_base<const P: u64, M: ResourceMarker>(
    _matrix: &mut [Fp<P, M>],
    _parent_cols: usize,
    _m: usize,
    _col_lo: usize,
    _col_hi: usize,
    _perm: &mut [usize],
    _pivot_cols: &mut Vec<usize>,
    _scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> Option<usize> {
    None
}

/// Non-allocating lane-class probe for [`fp_try_ple_panel_base`].
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn fp_ple_panel_lane<const P: u64, M: ResourceMarker>() -> Option<PlePanelLane> {
    Fp::<P, M>::TABLES?;
    if fp_medium_eligible::<P>() {
        return crate::simd::maybe_fp_medium_ple()
            .is_some()
            .then_some(PlePanelLane::U16);
    }
    (fp_small_enabled::<P>() && crate::simd::maybe_fp_small_ple().is_some())
        .then_some(PlePanelLane::Byte)
}

#[cfg(not(feature = "simd"))]
#[inline]
#[allow(clippy::extra_unused_type_parameters)] // The marker of the `simd` signature.
pub(crate) fn fp_ple_panel_lane<const P: u64, M: ResourceMarker>() -> Option<PlePanelLane> {
    None
}

/// The pivot inverse table of `Fp<P, M>` for `251 < P < 65536`, or `None`
/// when its policy prohibits it.
#[cfg(feature = "simd")]
#[inline]
pub(crate) fn medium_prime_inverses<const P: u64, M: ResourceMarker>() -> Option<&'static [u16]> {
    Fp::<P, M>::TABLES.map(|permit| permit.medium_prime_inverses(P))
}

/// Medium-prime PLE base-case dispatch helper.
///
/// Operates on `Fp<P>` matrices with `P ∈ (251, 65536)`. Packs the
/// column window into canonical u16 storage via `Fp::value()`, invokes
/// the AVX2 u16-lane panel-base kernel via
/// [`crate::simd::maybe_fp_medium_ple`], propagates row swaps to cells
/// outside the column window via cycle decomposition, and unpacks the
/// (already-permuted) window scratch back into Montgomery storage via
/// `Fp::new`.
///
/// Returns `Some(rank)` on success; `None` when the kernel declined
/// (P out of range, simd feature disabled, AVX2 unavailable). The
/// caller falls back to `ple_base_direct` in this case.
#[cfg(all(feature = "simd", not(verify_lean)))]
#[allow(clippy::too_many_arguments)]
fn fp_try_ple_panel_base_medium<const P: u64, M: ResourceMarker>(
    matrix: &mut [Fp<P, M>],
    parent_cols: usize,
    m: usize,
    col_lo: usize,
    col_hi: usize,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    scratch: &mut PanelScratch<P, M>,
) -> Option<usize> {
    if !fp_medium_eligible::<P>() {
        return None;
    }
    let fns = crate::simd::maybe_fp_medium_ple()?;
    debug_assert_eq!(
        matrix.len(),
        m * parent_cols,
        "fp_try_ple_panel_base_medium: matrix shape"
    );
    debug_assert_eq!(perm.len(), m, "fp_try_ple_panel_base_medium: perm length");
    debug_assert!(
        col_lo <= col_hi && col_hi <= parent_cols,
        "fp_try_ple_panel_base_medium: col window out of bounds"
    );

    let win = col_hi - col_lo;
    if m == 0 || win == 0 {
        return Some(0);
    }

    let p_u16 = P as u16;
    let inv_table = medium_prime_inverses::<P, M>()?;

    // A local Vec until the write-back, as in the small-prime panel base.
    let mut window = std::mem::take(&mut scratch.words);
    window.clear();
    window.reserve(m * win);
    for r in 0..m {
        let row_base = r * parent_cols + col_lo;
        window.extend(matrix[row_base..row_base + win].iter().map(|cell| {
            let canon = cell.value() as u16;
            debug_assert!((canon as u64) < P, "non-canonical cell");
            canon
        }));
    }

    let PanelScratch {
        row_perm,
        pivot_cols: pivot_cols_local,
        ..
    } = scratch;
    row_perm.clear();
    row_perm.extend(0..m);
    pivot_cols_local.clear();
    pivot_cols_local.reserve(win.min(m));

    let rank = (fns.ple_panel_base_fn)(
        &mut window,
        m,
        win,
        p_u16,
        inv_table,
        row_perm,
        pivot_cols_local,
    );

    apply_row_perm_outside_window::<P, M>(matrix, parent_cols, m, col_lo, col_hi, scratch);

    apply_perm_indices(perm, &scratch.row_perm, &mut scratch.indices);

    debug_assert_eq!(window.len(), m * win);
    for (r, cells) in window.chunks_exact(win).enumerate() {
        let row_base = r * parent_cols + col_lo;
        for (dst, &canon) in matrix[row_base..row_base + win].iter_mut().zip(cells) {
            debug_assert!((canon as u64) < P, "non-canonical cell post-kernel");
            *dst = Fp::<P, M>::new(canon as u64);
        }
    }
    scratch.words = window;

    for off in &scratch.pivot_cols {
        pivot_cols.push(col_lo + off);
    }

    Some(rank)
}

/// Rearranges the rows of `matrix` according to `scratch.row_perm`, leaving
/// the column window `[col_lo, col_hi)` untouched (the kernel already
/// permuted it in its own scratch buffer). `row_perm[k]` is the original
/// index of the row that now sits at row `k`.
#[cfg(all(feature = "simd", not(verify_lean)))]
fn apply_row_perm_outside_window<const P: u64, M: ResourceMarker>(
    matrix: &mut [Fp<P, M>],
    parent_cols: usize,
    m: usize,
    col_lo: usize,
    col_hi: usize,
    scratch: &mut PanelScratch<P, M>,
) {
    if col_lo == 0 && col_hi == parent_cols {
        return;
    }
    let PanelScratch {
        row_perm,
        indices: where_now,
        ..
    } = scratch;
    // `where_now[src] = dst`: the row originally at `src` now lives at `dst`.
    where_now.clear();
    where_now.resize(m, 0);
    for (dst, &src) in row_perm.iter().enumerate() {
        where_now[src] = dst;
    }

    if where_now.iter().enumerate().all(|(i, &v)| i == v) {
        return;
    }

    // `cycle` and `buf` are filled by push in the loop, so they work as
    // locals and return to the scratch afterwards.
    let mut cycle = std::mem::take(&mut scratch.cycle);
    let mut buf = std::mem::take(&mut scratch.cells);
    let PanelScratch {
        indices: where_now,
        visited,
        ..
    } = scratch;
    visited.clear();
    visited.resize(m, false);
    for start in 0..m {
        if visited[start] || where_now[start] == start {
            visited[start] = true;
            continue;
        }
        cycle.clear();
        let mut cur = start;
        while !visited[cur] {
            cycle.push(cur);
            visited[cur] = true;
            cur = where_now[cur];
        }
        // The row originally at `cycle[i]` now lives at
        // `cycle[(i + 1) % len]`: buffer the cycle's outside-window cells,
        // then redistribute them.
        let outside_len_left = col_lo;
        let outside_len_right = parent_cols - col_hi;
        let outside_total = outside_len_left + outside_len_right;
        if outside_total == 0 {
            continue;
        }
        buf.clear();
        buf.reserve(cycle.len() * outside_total);
        for &pos in cycle.iter() {
            let row_base = pos * parent_cols;
            buf.extend_from_slice(&matrix[row_base..row_base + col_lo]);
            buf.extend_from_slice(&matrix[row_base + col_hi..row_base + parent_cols]);
        }
        for i in 0..cycle.len() {
            let dst_pos = cycle[(i + 1) % cycle.len()];
            let dst_row_base = dst_pos * parent_cols;
            let buf_base = i * outside_total;
            matrix[dst_row_base..dst_row_base + col_lo]
                .copy_from_slice(&buf[buf_base..buf_base + col_lo]);
            matrix[dst_row_base + col_hi..dst_row_base + col_hi + outside_len_right]
                .copy_from_slice(
                    &buf[buf_base + outside_len_left
                        ..buf_base + outside_len_left + outside_len_right],
                );
        }
    }
    scratch.cycle = cycle;
    scratch.cells = buf;
}

/// Composes the caller's permutation tracker `perm` with the kernel's
/// `row_perm`: `perm_new[k] = perm_old[row_perm[k]]`, with `perm_old` copied
/// into the caller's buffer.
#[cfg(all(feature = "simd", not(verify_lean)))]
fn apply_perm_indices(perm: &mut [usize], row_perm: &[usize], perm_old: &mut Vec<usize>) {
    debug_assert_eq!(perm.len(), row_perm.len());
    perm_old.clear();
    perm_old.extend_from_slice(perm);
    for (k, slot) in perm.iter_mut().enumerate() {
        *slot = perm_old[row_perm[k]];
    }
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_try_make_chain_poly_arith<const P: u64, M: ResourceMarker>(
    _n: usize,
) -> Option<Box<dyn crate::field::matrix::ChainPolyArith<Fp<P, M>>>> {
    None
}

#[cfg(not(feature = "simd"))]
#[inline]
pub(crate) fn fp_chain_poly_arith_available<const P: u64>() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_row_panel_width_stays_within_the_budget() {
        // (budgeted columns, column group, n) -> block width
        for (cols, group, n, width) in [
            (64, 4, 4096, 64),
            (67, 4, 4096, 64),
            (3, 4, 4096, 3),
            (0, 4, 4096, 1),
            (256, 4, 100, 100),
            (5, 1, 4096, 5),
        ] {
            assert_eq!(
                byte_row_panel_width(cols, group, n),
                width,
                "{cols} {group} {n}"
            );
        }
    }

    /// Every row runs once, with its own raw row, in a piece that stays in
    /// one segment and one grain window of the concatenated rows.
    #[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
    #[test]
    fn row_tasks_cover_each_row_once_within_its_window() {
        use std::sync::Mutex;

        let check = |rows: &[usize], grain: usize| {
            let offsets: Vec<usize> = rows
                .iter()
                .scan(0, |offset, &r| {
                    let start = *offset;
                    *offset += r;
                    Some(start)
                })
                .collect();
            let total: usize = rows.iter().sum();
            let mut outs: Vec<Vec<usize>> = rows.iter().map(|&r| vec![0; 3 * r]).collect();
            let mut raws: Vec<Vec<u8>> = rows.iter().map(|&r| vec![0; r]).collect();
            let windows = Mutex::new(Vec::new());
            let mut segments: Vec<_> = rows
                .iter()
                .zip(outs.iter_mut().zip(&mut raws))
                .map(|(&rows, (out, raw))| RowSegment { rows, out, raw })
                .collect();
            let tasks = gemm_row_tasks(grain, &mut segments, |segment, start, out, raw| {
                let len = raw.len();
                assert_eq!(out.len(), 3 * len);
                assert!(len > 0 || total == 0 || rows[segment] == 0);
                let first = offsets[segment] + start;
                if len > 0 {
                    assert_eq!(first / grain, (first + len - 1) / grain, "{rows:?}/{grain}");
                    windows.lock().unwrap().push(first / grain);
                }
                for (i, cell) in out.iter_mut().enumerate() {
                    *cell += start + i / 3 + 1;
                }
                raw.iter_mut().for_each(|byte| *byte += 1);
            });
            assert_eq!(tasks, total.div_ceil(grain).max(1), "{rows:?}/{grain}");
            for (out, raw) in outs.iter().zip(&raws) {
                assert!(raw.iter().all(|&byte| byte == 1), "{rows:?}/{grain}");
                for (i, &cell) in out.iter().enumerate() {
                    assert_eq!(cell, i / 3 + 1, "{rows:?}/{grain}");
                }
            }
            let mut windows = windows.into_inner().unwrap();
            windows.sort_unstable();
            windows.dedup();
            if grain < total {
                assert_eq!(windows, (0..tasks).collect::<Vec<_>>());
            }
        };
        for workers in [1, 2, 3, 5] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(|| {
                    for rows in [
                        &[0][..],
                        &[1],
                        &[65],
                        &[5, 0, 7, 3],
                        &[63, 64, 65],
                        &[1, 1, 1],
                    ] {
                        for grain in [1, 2, 3, 4, 7, 64, 65, 200] {
                            check(rows, grain);
                        }
                    }
                });
        }
    }

    #[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
    mod staged_rows {
        use super::*;
        use crate::field::panel_gemm::{
            in_parallel_base_batch, with_base_batch, CompactResidues, ProductParts,
        };
        use crate::field::resources::Ordinary;
        use crate::field::ConstField;
        use crate::reference::{BytePrimeBatch, BytePrimeKernel, Routes};
        use std::num::NonZeroUsize;
        use std::panic::{catch_unwind, AssertUnwindSafe};

        fn in_pool<R: Send>(workers: usize, f: impl FnOnce() -> R + Send) -> R {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(f)
        }

        #[test]
        fn staged_grain_fills_the_caller_budget() {
            let requested = NonZeroUsize::new(7);
            let grain = |rows, k, n, requested| {
                staged_row_grain(3, rows, (k, n), requested, BytePrimeBatch::Automatic)
            };
            in_pool(1, || assert_eq!(grain(195, 63, 65, requested), None));
            in_pool(3, || {
                assert_eq!(grain(195, 63, 65, requested), Some(7));
                assert_eq!(grain(7, 63, 65, requested), None);
                // A batch member's tasks stay within its share of the pool.
                assert_eq!(
                    with_base_batch(false, 2, || grain(195, 63, 65, requested)),
                    Some(98)
                );
                assert_eq!(
                    with_base_batch(true, 1, || grain(195, 63, 65, requested)),
                    None
                );
                // Each default task carries at least an L2 of byte products.
                let (k, n) = (64, 64);
                let floor = crate::tuning::host_caches().l2.div_ceil(k * n);
                assert_eq!(grain(2 * floor - 1, k, n, None), None);
                let two_products =
                    |rows| staged_row_grain(2, rows, (k, n), None, BytePrimeBatch::Automatic);
                assert_eq!(two_products(3 * floor - 1), None);
                assert_eq!(two_products(3 * floor), Some(floor));
                assert_eq!(grain(3 * floor, k, n, None), None);
                assert_eq!(grain(12 * floor, k, n, None), None);
                // Three products fill the pool but leave a partial wave on two workers.
                let nested = |rows| with_base_batch(false, 2, || grain(rows, k, n, None));
                assert_eq!(nested(4 * floor - 1), None);
                assert_eq!(nested(4 * floor), Some(2 * floor));
            });
        }

        type F = Fp<7>;

        fn borrowed(
            operands: &[(FieldMatrix<F>, FieldMatrix<F>)],
        ) -> Vec<BaseProduct<'_, 7, Ordinary>> {
            operands
                .iter()
                .map(|(a, b)| BaseProduct::new(a, b))
                .collect()
        }

        fn operands(shapes: &[(usize, usize, usize)]) -> Vec<(FieldMatrix<F>, FieldMatrix<F>)> {
            shapes
                .iter()
                .enumerate()
                .map(|(s, &(m, k, n))| {
                    let entry = |i: usize| F::new(((i * 5 + s * 3) % 7) as u64);
                    let mut a = FieldMatrix::new(m, k, F::zero());
                    let mut b = FieldMatrix::new(k, n, F::zero());
                    (0..m * k).for_each(|i| a.set(i / k, i % k, entry(i)));
                    (0..k * n).for_each(|i| b.set(i / n, i % n, entry(i + 1)));
                    (a, b)
                })
                .collect()
        }

        #[test]
        fn staged_sweep_recovers_lent_parts_after_a_task_unwinds() {
            let operands = operands(&[(5, 3, 2), (1, 3, 2), (9, 3, 2)]);
            let mut pairs = borrowed(&operands);
            let expected: Vec<_> = operands
                .iter()
                .map(|(a, b)| crate::field::matrix::gemm(a, b))
                .collect();
            let residues =
                || fp_compact_residues::<7, Ordinary>(Routes::AUTOMATIC, 1, 3, 2).unwrap();
            let panicking = CompactResidues {
                multiply: |_, _, _, _, _| std::panic::resume_unwind(Box::new(())),
                ..residues()
            };
            // Every row task can re-enter its worker's prime GEMM store.
            let observing = CompactResidues {
                multiply: |choice, left, bt, shape, dest| {
                    with_prime_gemm_store(|part| assert!(part.is_some()));
                    let residues = fp_compact_residues::<7, Ordinary>(choice, 1, 3, 2).unwrap();
                    (residues.multiply)(choice, left, bt, shape, dest);
                },
                ..residues()
            };
            in_pool(2, || {
                let mut parts: Vec<ProductParts> =
                    (0..3).map(|_| ProductParts::default()).collect();
                for lent in [true, false] {
                    let panic = catch_unwind(AssertUnwindSafe(|| {
                        let parts = lent.then_some(&mut parts[..]);
                        fp_small_staged_sweep::<7, Ordinary>(&mut pairs, parts, &panicking, 4)
                    }));
                    assert!(panic.unwrap_err().is::<()>());
                    assert!(!in_parallel_base_batch());
                    let held = crate::field::panel_gemm::prime_gemm_scratch_bytes();
                    assert_eq!(held > 0, !lent);
                    for grain in [1, 4, 14] {
                        let parts = lent.then_some(&mut parts[..]);
                        let (products, tasks) = fp_small_staged_sweep::<7, Ordinary>(
                            &mut pairs, parts, &observing, grain,
                        );
                        assert_eq!(products, expected, "grain {grain}, lent {lent}");
                        assert_eq!(tasks, 15usize.div_ceil(grain));
                    }
                }
            });
        }

        #[test]
        fn staged_sweep_reuses_only_the_submitters_unlent_buffers() {
            use crate::field::panel_gemm::{
                prime_gemm_scratch_bytes, release_thread_scratch, retained_thread_scratch_bytes,
            };

            let operands = operands(&[(65, 3, 2); 3]);
            let mut pairs = borrowed(&operands);
            let residues = fp_compact_residues::<7, Ordinary>(Routes::AUTOMATIC, 1, 3, 2).unwrap();
            in_pool(2, || {
                let mut parts: Vec<ProductParts> =
                    (0..3).map(|_| ProductParts::default()).collect();
                for lent in [false, true] {
                    let caller = rayon::current_thread_index().unwrap();
                    let mut held = None;
                    for _ in 0..2 {
                        let parts = lent.then_some(&mut parts[..]);
                        let (_, tasks) =
                            fp_small_staged_sweep::<7, Ordinary>(&mut pairs, parts, &residues, 98);
                        assert_eq!(tasks, 2);
                        let bytes = rayon::broadcast(|worker| {
                            assert_eq!(retained_thread_scratch_bytes(), 0);
                            let bytes = prime_gemm_scratch_bytes();
                            assert_eq!(bytes > 0, !lent && worker.index() == caller);
                            bytes
                        });
                        assert_eq!(*held.get_or_insert(bytes[caller]), bytes[caller]);
                    }
                    release_thread_scratch();
                    assert_eq!(prime_gemm_scratch_bytes(), 0);
                }
            });
        }

        /// A quadratic product that splits its rows takes a base result from
        /// each operand sum that has room for `m * n` cells: the `m x k` left
        /// sum if `k >= n`, the `k x n` right sum if `k >= m`.
        #[test]
        fn split_rows_place_results_in_the_operand_sums() {
            use crate::field::matrix::{fieldmatrix_new_count, reset_fieldmatrix_new_count};
            use crate::field::panel_gemm::release_thread_scratch;
            use crate::gfpn::{ConstQuotient, ConstQuotientConfig};

            struct Gf49;
            impl ConstQuotientConfig<2> for Gf49 {
                type BaseField = F;
                const MODULUS: [F; 2] = [Fp::new(3), Fp::new(6)];
            }
            let matrix = |m, n, salt: usize| {
                let cell = |i| Fp::new((i * i + salt) as u64);
                let cells: Vec<_> = (0..m * n)
                    .map(|i| ConstQuotient::<2, Gf49>::new([cell(i), cell(i + 1)]))
                    .collect();
                FieldMatrix::from_row_major(m, n, cells.into())
            };
            for (m, k, n) in [(64, 64, 64), (65, 64, 63), (63, 64, 65), (65, 33, 65)] {
                let reused = u64::from(k >= n) + u64::from(k >= m);
                let (a, b) = (matrix(m, k, 1), matrix(k, n, 2));
                in_pool(2, || {
                    let run = |schedule| {
                        let routes = Routes::AUTOMATIC.with_byte_prime_batch(schedule);
                        rayon::broadcast(|_| {
                            release_thread_scratch();
                            reset_fieldmatrix_new_count();
                        });
                        let product = crate::reference::gemm(routes, &a, &b);
                        let counts = rayon::broadcast(|_| fieldmatrix_new_count());
                        (product, counts.iter().sum::<u64>())
                    };
                    let (expected, whole) = run(BytePrimeBatch::Products);
                    let (product, split) = run(BytePrimeBatch::SplitRows);
                    assert_eq!(product, expected);
                    assert_eq!(whole - split, reused, "{m}x{k}x{n}");
                });
            }
        }

        /// The packed scalar byte route splits rows like the vector route,
        /// and a batch forced to the portable register block does not.
        #[test]
        fn staged_batch_follows_the_scalar_byte_route() {
            let (k, n) = (64, 65);
            let m = crate::tuning::host_caches().l2.div_ceil(k * n);
            let operands = operands(&[(m, k, n); 3]);
            let mut pairs = borrowed(&operands);
            let expected: Vec<_> = operands
                .iter()
                .map(|(a, b)| crate::field::matrix::gemm(a, b))
                .collect();
            let batch = F::CONCURRENT_PANEL_PRODUCTS.expect("prime batch hook");
            in_pool(2, || {
                // The pool's threads end with the test, and their flags too.
                FORCE_SCALAR_BYTE_GEMM.set(true);
                let mut run = |routes| {
                    crate::field::matrix::observe_gemm(|| batch(routes, &mut pairs, true, None))
                };
                let split = Routes::AUTOMATIC.with_byte_prime_batch(BytePrimeBatch::SplitRows);
                let (products, observed) = run(split);
                assert_eq!(products, expected);
                assert_eq!(observed.base_row_tasks(), Some(2));
                assert_eq!(observed.base_task_rows(), Some((3 * m).div_ceil(2)));
                assert_eq!(observed.prime_route(), Some(PrimeGemmRoute::ScalarByte));
                assert_eq!(observed.byte_register_block, Some(false));
                let (products, observed) =
                    run(split.with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock));
                assert_eq!(products, expected);
                assert_eq!(observed.base_row_tasks(), None);
            });
        }
    }

    use crate::kernels::backend::contract::{assert_each, Implementation};

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn byte_prime_lower_leaf_matches_substitution() {
        use crate::field::matrix::{FieldMatrix, UnitDiag};

        fn check<const P: u64>() {
            let max = Fp::<P>::new(P - 1);
            for m in [1, 2, 7, 8, 9] {
                for n in [0, 1, 63, 64, 65] {
                    for diagonal in [UnitDiag::Stored, UnitDiag::Implicit] {
                        // Maximal residues below a unit or junk diagonal.
                        let mut a = FieldMatrix::new(m, m, max);
                        for i in 0..m {
                            a.set(i, (i + 1) % m, Fp::new(i as u64 % P));
                            if diagonal == UnitDiag::Stored {
                                a.set(i, i, Fp::new(1));
                            }
                        }
                        let mut b = FieldMatrix::new(m, n, max);
                        for i in 0..m {
                            for j in (i % 3..n).step_by(3) {
                                b.set(i, j, Fp::new((i * n + j) as u64 % P));
                            }
                        }
                        let mut want = b.clone();
                        for i in 0..m {
                            for k in i + 1..m {
                                for j in 0..n {
                                    let v = want.get(k, j) - a.get(k, i) * want.get(i, j);
                                    want.set(k, j, v);
                                }
                            }
                        }
                        let mut got = b.clone();
                        assert!(fp_try_lower_leaf(
                            &a.submat(.., ..),
                            &mut got.submat_mut(.., ..),
                            diagonal
                        ));
                        assert_eq!(got, want, "P={P} m={m} n={n} {diagonal:?}");
                    }
                }
            }
            // A stored non-unit diagonal takes the generic loop.
            let a = FieldMatrix::new(2, 2, max);
            let mut b = FieldMatrix::new(2, 1, max);
            assert!(!fp_try_lower_leaf(
                &a.submat(.., ..),
                &mut b.submat_mut(.., ..),
                UnitDiag::Stored
            ));
        }
        check::<3>();
        check::<7>();
        check::<251>();
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn prime_schur_max_products_across_exact_chunks_and_ragged_tiles() {
        use crate::field::matrix::FieldMatrix;
        use gf2_kernels_simd::fp_small_f32::{max_schur_depth, M_R, N_R};

        gf2_kernels_simd::contract::require_detected("avx2+fma", crate::simd::maybe_fp_small_f32());
        type F = Fp<251>;
        let (m, n) = (65, N_R + 1);
        let exact = max_schur_depth(251);
        let cap = f32_k_chunk_cap();
        let max = F::from_raw_storage(250);
        let one = F::new(1);
        for k in [
            exact - 1,
            exact,
            exact + 1,
            2 * exact,
            cap - 1,
            cap,
            cap + 1,
        ] {
            let mut a = FieldMatrix::new(m, k, max);
            for i in (0..m).step_by(M_R) {
                a.row_mut(i).fill(F::new(i as u64));
            }
            // Negating the canonical right operand packs 250.
            let mut b = FieldMatrix::new(k, n, one);
            for i in 0..k {
                b.set(i, 0, F::new(0));
            }
            let mut out = FieldMatrix::new(m, n, max);
            assert!(fp_try_schur_update(
                crate::reference::Routes::AUTOMATIC,
                &a.submat(.., ..),
                &b.submat(.., ..),
                &mut out.submat_mut(.., ..),
                None,
            ));
            let mut expected = FieldMatrix::new(m, n, max);
            for i in 0..m {
                expected.row_mut(i)[1..].fill(max - a.get(i, 0) * F::new(k as u64));
            }
            assert_eq!(out, expected);
        }
    }

    const WORD_BOUNDARY_LENS: &[usize] = &[0, 1, 63, 64, 65, 127, 128, 129, 255, 256, 257];

    #[test]
    #[cfg(feature = "simd")]
    fn medium_prime_inverses_build_once_under_concurrent_first_use() {
        use crate::field::resources::{take_table_observations, TableKind};
        use std::sync::{Arc, Barrier};

        // No other test requests this prime.
        const P: u64 = 65_497;
        const THREADS: usize = 12;
        let start = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    take_table_observations();
                    start.wait();
                    let table = medium_prime_inverses::<P, crate::field::resources::Ordinary>()
                        .expect("ordinary admits the table");
                    (table, take_table_observations()[TableKind::MediumInverse])
                })
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("inverse-table builder panicked"))
            .collect();

        let table = results[0].0;
        assert!(results.iter().all(|(t, _)| std::ptr::eq(*t, table)));
        assert_eq!(results.iter().map(|(_, c)| c.build).sum::<usize>(), 1);
        // The builder takes the lock, and only a thread that probed the empty
        // slot can take it.
        assert!(results
            .iter()
            .all(|(_, c)| c.published == 1 && (c.build..=c.slow).contains(&c.lock)));
        for v in 1..P {
            assert_eq!(u64::from(table[v as usize]) * v % P, 1);
        }
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn byte_primes_without_vector_kernels_execute_the_packed_product() {
        use crate::bench_seed::fp_matrix_from_seed;
        use crate::field::{matrix::gemm, FiniteField};

        fn check<const P: u64>(n: usize) {
            let (m, k) = (4, 65);
            let a = fp_matrix_from_seed::<P>(m, k, 1);
            let b = fp_matrix_from_seed::<P>(k, n, 2);
            let native_product = gemm(&a, &b);
            let mut part = Default::default();
            let mut packed_product = vec![Fp::<P>::new(0); m * n];
            FORCE_SCALAR_BYTE_GEMM.with(|flag| flag.set(true));
            for scratch in [None, Some(&mut part)] {
                packed_product.fill(Fp::<P>::new(0));
                assert!(Fp::<P>::try_simd_gemm_row_major(
                    crate::reference::Routes::AUTOMATIC,
                    a.as_data_slice(),
                    b.as_data_slice(),
                    m,
                    k,
                    n,
                    &mut packed_product,
                    scratch,
                ));
                assert_eq!(packed_product, native_product.as_data_slice());
            }
            let route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n);
            let capability = Fp::<P>::gemm_capability(crate::reference::Routes::AUTOMATIC, m, k, n);
            use crate::field::matrix::observe_gemm;
            use crate::reference::{self, BytePrimeKernel, Routes};
            let block =
                Routes::AUTOMATIC.with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock);
            let (forced, observed) = observe_gemm(|| block.on(&a) * &b);
            assert_eq!(forced, native_product);
            assert_eq!(observed.byte_register_block, Some(true));
            assert_eq!(observed.prime_route(), None);
            assert_eq!(
                reference::prime_gemm_route::<Fp<P>>(block, m, k, n),
                PrimeGemmRoute::Deferred
            );
            let forced_capability = Fp::<P>::gemm_capability(block, m, k, n);
            assert_eq!(forced_capability.lane_width, 4);
            assert!(!forced_capability.classical);
            assert!(Fp::<P>::compact_residues(block, m, k, n).is_none());
            let (packed, observed) = observe_gemm(|| gemm(&a, &b));
            assert_eq!(packed, forced);
            assert_eq!(observed.byte_register_block, Some(false));
            assert_eq!(observed.prime_route(), Some(route));
            FORCE_SCALAR_BYTE_GEMM.with(|flag| flag.set(false));

            assert_eq!(route, PrimeGemmRoute::ScalarByte);
            assert!(capability.classical);
            assert_eq!(
                capability.lane_width,
                PrimeGemmRoute::ScalarByte.lane_width()
            );
        }

        check::<7>(63);
        check::<251>(8);
        check::<251>(512);
    }

    #[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
    #[test]
    fn mersenne31_grain_respects_product_share() {
        use crate::field::panel_gemm::with_base_batch;

        let l2 = tuning::host_caches().l2;
        let requested = None;
        let rows = 17 * M31_GEMM_ROWS;
        with_base_batch(false, 1, || {
            assert_eq!(m31_row_grain((rows, l2, 1), requested, l2), rows);
        });
        with_base_batch(false, 3, || {
            let grain = m31_row_grain((rows, l2, 1), requested, l2);
            assert_eq!(rows.div_ceil(grain), 3);
            assert_eq!(grain % M31_GEMM_ROWS, 0);
            assert_eq!(
                m31_row_grain((M31_GEMM_ROWS, 1, 1), requested, l2),
                M31_GEMM_ROWS
            );
        });
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn mersenne31_skinny_output_auto_admission_inventory() {
        use crate::tuning::SkinnyOutputGemm;

        // Direct cells from field_matrix_gemm, fieldmatrix_gemm,
        // field_matrix_fusion, mersenne_gemm_regression and strassen_threshold.
        // Include the latter's classical leaf sizes from the threshold sweep.
        // At sufficient width and L2 capacity a direct strip spans the full
        // inner dimension. Below either bound the same product uses panels.
        let squares = [
            (16, 2 << 10),
            (32, 8 << 10),
            (64, 32 << 10),
            (128, 128 << 10),
            (256, 512 << 10),
            (512, 2 << 20),
            (1024, 8 << 20),
            (2048, 32 << 20),
            (4096, 128 << 20),
        ];
        let cells = squares
            .into_iter()
            .map(|(side, l2)| ((side, side, side), l2))
            .chain([((1024, 1024, 8), 64 << 10), ((1024, 1024, 32), 256 << 10)]);
        let caches = tuning::host_caches();
        for (shape, min_l2) in cells {
            for l2 in [min_l2 - 1, min_l2, 256 << 10, caches.l2] {
                let caches = crate::compute::HostCaches { l2, ..caches };
                let plan = M31GemmPlan::new(shape, SkinnyOutputGemm::default(), caches).unwrap();
                let width = (caches.l1d / 2)
                    / (M31_GEMM_FOLD_GROUP * size_of::<Fp<M31>>() * M31_GEMM_STRIP)
                    * M31_GEMM_STRIP;
                let direct = l2 >= min_l2 && shape.2 <= width;
                assert_eq!(
                    plan.panel_cols == M31_GEMM_STRIP && plan.packed_depth == shape.1,
                    direct,
                    "shape {shape:?}, private L2 {l2}"
                );
                assert!(plan.right_words * size_of::<u32>() <= l2 / 2);
            }
        }
    }

    /// The `Fp<P>` operations the tests of this module take as their
    /// reference, required to agree with integer arithmetic modulo `P`.
    fn fp_reference_matches_integers<const P: u64>() {
        let p = u128::from(P);
        for i in 0..257u64 {
            let x = i.wrapping_mul(1_000_003).wrapping_add(17);
            let y = i.wrapping_mul(2_000_033).wrapping_add(23);
            let (a, b) = (Fp::<P>::new(x), Fp::<P>::new(y));
            let (x, y) = (u128::from(x % P), u128::from(y % P));
            assert_eq!(u128::from((a + b).value()), (x + y) % p, "add P={P}, i={i}");
            assert_eq!(
                u128::from((a - b).value()),
                (x + p - y) % p,
                "sub P={P}, i={i}"
            );
            assert_eq!(u128::from((a * b).value()), x * y % p, "mul P={P}, i={i}");
        }
    }

    /// Whether this build publishes `bundle`. A `simd` build must, so a host
    /// without `features` fails there.
    fn published<T>(features: &str, bundle: Option<T>) -> bool {
        cfg!(feature = "simd") && {
            gf2_kernels_simd::contract::require_detected(features, bundle);
            true
        }
    }

    /// Runs the reference check on every host, then `accelerated` when the
    /// kernel bundle behind `dispatch` is published.
    fn assert_against_reference<const P: u64>(
        dispatch: &str,
        published: bool,
        accelerated: &dyn Fn(),
    ) {
        let reference: &dyn Fn() = &fp_reference_matches_integers::<P>;
        let mut implementations = vec![Implementation::new(
            format!("Fp<{P}> element operations"),
            reference,
        )];
        if published {
            implementations.push(Implementation::new(
                format!("{dispatch}, P = {P}"),
                accelerated,
            ));
        }
        assert_each(&implementations, |run| run());
    }

    /// Fills an output buffer of `Fp<251>` elements.
    type Fill<'a> = &'a dyn Fn(&mut [Fp<251>]);

    /// `sum_t lhs[t] * rhs[t]` in integer arithmetic modulo `P`.
    fn integer_dot<const P: u64>(lhs: &[Fp<P>], rhs: &[Fp<P>]) -> u128 {
        let products = lhs
            .iter()
            .zip(rhs)
            .map(|(x, y)| u128::from(x.value()) * u128::from(y.value()) % u128::from(P));
        products.sum::<u128>() % u128::from(P)
    }

    fn check_prepack_matvec<const P: u64>(lens: &[usize]) {
        for &k in lens {
            let shapes: Vec<_> = lens.iter().map(|&m| (m, k)).collect();
            check_prepack_matvec_shapes::<P>(&shapes);
        }
    }

    fn check_prepack_matvec_shapes<const P: u64>(shapes: &[(usize, usize)]) {
        use crate::field::{
            matrix::{FieldMatrix, PackedMatvecRoute},
            vec::FieldVec,
            FiniteField,
        };

        for &(m, k) in shapes {
            let a: FieldVec<Fp<P>> = (0..(m * k) as u64)
                .map(|i| Fp::new(i.wrapping_mul(1_000_003).wrapping_add(17)))
                .collect();
            let matrix = FieldMatrix::from_raw_parts(m, k, a);
            let packed = Fp::<P>::try_prepack_matvec(matrix.as_data_slice(), m, k);
            if cfg!(feature = "simd") && m > 0 && k > 0 {
                let features = if P >= 1 << 16 && P < 1 << 32 {
                    "avx2+fma"
                } else {
                    "avx2"
                };
                gf2_kernels_simd::contract::require_detected(features, packed.as_ref());
            }
            if P >= 1 << 16 && P < 1 << 32 {
                assert_eq!(
                    packed.is_some(),
                    crate::simd::maybe_fp_medium_f64().is_some(),
                    "word prime P={P} takes the packed f64 route"
                );
            }

            for (scale, offset) in [(2_654_435_761, 11), (40_503, 7)] {
                let x: FieldVec<Fp<P>> = (0..k as u64)
                    .map(|i| Fp::new(i.wrapping_mul(scale).wrapping_add(offset)))
                    .collect();
                let expected: Vec<_> = (0..m)
                    .map(|r| {
                        let row = &matrix.as_data_slice()[r * k..(r + 1) * k];
                        Fp::new(integer_dot(row, x.as_slice()) as u64)
                    })
                    .collect();
                assert_eq!(matrix.matvec(&x).as_slice(), expected, "P={P} m={m} k={k}");

                let w: FieldVec<Fp<P>> = (0..m as u64)
                    .map(|i| Fp::new(i.wrapping_mul(scale ^ 0x5555).wrapping_add(3)))
                    .collect();
                let expected_t: Vec<_> = (0..k)
                    .map(|c| {
                        let col: Vec<_> = (0..m).map(|r| matrix.get(r, c)).collect();
                        Fp::new(integer_dot(&col, w.as_slice()) as u64)
                    })
                    .collect();
                assert_eq!(
                    matrix.matvec_transpose(&w).as_slice(),
                    expected_t,
                    "transpose P={P} m={m} k={k}"
                );

                if let Some(packed) = &packed {
                    let mut actual = vec![Fp::new(P - 1); m];
                    packed.matvec(x.as_slice(), &mut actual);
                    assert_eq!(actual, expected, "prepacked P={P} m={m} k={k}");

                    let mut fused = vec![Fp::new(P - 1); m];
                    let fused_t =
                        packed.matvec_and_transposed(x.as_slice(), w.as_slice(), &mut fused);
                    assert_eq!(fused_t.is_some(), P >= 1 << 16, "fused route P={P}");
                    if let Some(fused_t) = fused_t {
                        assert_eq!(fused, expected, "fused A·x P={P} m={m} k={k}");
                        assert_eq!(fused_t, expected_t, "fused Aᵀ·w P={P} m={m} k={k}");
                    } else {
                        assert_eq!(fused, vec![Fp::new(P - 1); m]);
                    }
                    for route in [
                        PackedMatvecRoute::Auto,
                        PackedMatvecRoute::PerRow,
                        PackedMatvecRoute::RowPanel,
                    ] {
                        actual.fill(Fp::new(P - 1));
                        let supported = packed.matvec_with_route(x.as_slice(), &mut actual, route);
                        let word = P >= 1 << 16 && route != PackedMatvecRoute::Auto;
                        if word || P <= 251 && route == PackedMatvecRoute::PerRow {
                            assert!(!supported);
                            assert_eq!(actual, vec![Fp::new(P - 1); m]);
                        } else {
                            assert!(supported);
                            assert_eq!(actual, expected, "prepacked {route:?} P={P} m={m} k={k}");
                        }
                    }
                }
            }
        }
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn medium_block_product_matches_independent_column_dots() {
        const P: u64 = 65521;
        let (m, inner, width) = (5, 65, 3);
        let zero = Fp::<P>::new(0);
        let coords = zero.presentation_coordinates().unwrap();
        let a: Vec<_> = (0..m * inner)
            .map(|i| Fp::<P>::new(P - 1 - i as u64))
            .collect();
        let mut product = gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            MediumBlockProduct::pack(&a, inner, width, &coords),
        );
        for stride in [1, 257] {
            let b: Vec<_> = (0..inner * width)
                .map(|i| (P - 1 - (i as u64 * stride) % P) as u16)
                .collect();
            let mut out = vec![0; m * width];
            product.apply(&b, &mut out);
            for c in 0..width {
                let x: Vec<_> = b
                    .chunks_exact(width)
                    .map(|row| Fp::new(row[c].into()))
                    .collect();
                for (r, row) in a.chunks_exact(inner).enumerate() {
                    assert_eq!(u128::from(out[r * width + c]), integer_dot(row, &x));
                }
            }
        }
    }

    /// One plane and two, with a zero axis, skinny and near-square shapes.
    #[test]
    fn word_prepack_matvec_matches_integers_on_rectangular_shapes() {
        const SHAPES: &[(usize, usize)] = &[
            (0, 9),
            (9, 0),
            (8, 9),
            (63, 65),
            (65, 63),
            (1, 513),
            (513, 1),
            (2, 700),
            (700, 2),
            (512, 513),
        ];
        check_prepack_matvec_shapes::<65537>(SHAPES);
        check_prepack_matvec_shapes::<4_294_967_291>(SHAPES);
    }

    /// Shapes whose ordinary or fused product needs one entry fewer than,
    /// exactly and one entry more than the stack holds and than each class
    /// boundary below it.
    #[cfg(feature = "simd")]
    #[test]
    fn word_prepack_matvec_matches_integers_around_the_stack_classes() {
        fn check<const P: u64>() {
            let limit = fp_word_stack_entries::<P>();
            let classes = [12, 24, 48, 96, 192, 384, 768, 1536];
            let mut shapes = Vec::new();
            for edge in classes.into_iter().filter(|&c| c <= 2 * limit) {
                for entries in edge - 1..=edge + 1 {
                    // The ordinary product needs `max(m, k)` entries and the
                    // fused one `m + k`.
                    shapes.extend([(1, entries - 1), (entries - 1, 1), (3, entries)]);
                    shapes.push((entries / 2, entries - entries / 2));
                }
            }
            shapes.retain(|&(m, k)| m * k <= 1 << 18);
            check_prepack_matvec_shapes::<P>(&shapes);
        }
        check::<65537>();
        check::<4_294_967_291>();
    }

    #[cfg(feature = "simd")]
    fn word_pack<const P: u64>(m: usize, k: usize) -> (Vec<Fp<P>>, PackedFpWordMatrix<P>) {
        let a: Vec<Fp<P>> = (0..(m * k) as u64)
            .map(|i| Fp::new(i.wrapping_mul(1_000_003).wrapping_add(P - 2)))
            .collect();
        let packed = gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            PackedFpWordMatrix::<P>::try_pack(&a, m, k),
        );
        (a, packed)
    }

    /// Bytes the pack's own plane and residue buffers hold, `None` without them.
    #[cfg(feature = "simd")]
    fn word_pack_bytes<const P: u64>(packed: &PackedFpWordMatrix<P>) -> Option<[usize; 2]> {
        let slot = packed.scratch.borrow();
        let ([planes], [sums]) = slot.as_deref()?.buffers();
        Some([
            planes.capacity() * size_of::<f64>(),
            sums.capacity() * size_of::<u32>(),
        ])
    }

    #[cfg(feature = "simd")]
    mod word_scratch {
        use super::*;
        use crate::core_tuning as support;
        use crate::field::matrix::PackedMatvec;
        use crate::tuning::{self, CoreSelectors, CoreTuning};

        fn check<const P: u64>(m: usize, k: usize, owned: [bool; 2]) {
            let (_, pack) = word_pack::<P>(m, k);
            let x = vec![Fp::<P>::new(1); k];
            let w = vec![Fp::<P>::new(1); m];
            let mut out = w.clone();
            pack.matvec(&x, &mut out);
            assert_eq!(word_pack_bytes(&pack).is_some(), owned[0]);
            let (_, pack) = word_pack::<P>(m, k);
            pack.matvec_and_transposed(&x, &w, &mut out).unwrap();
            assert_eq!(word_pack_bytes(&pack).is_some(), owned[1]);
        }

        support::fresh_tuning_test!(
            word_stack_default_fits_both_products,
            {
                check::<65537>(4, 13, [false, false]);
                check::<4_294_967_291>(4, 13, [false, false]);
            },
            word_stack_budget_moves_both_products,
            {
                // A class of 24 one-plane entries or 12 two-plane entries.
                let budget = 24 * (size_of::<f64>() + size_of::<u32>());
                let mut selectors = CoreSelectors::CONSERVATIVE;
                selectors.gemm = selectors.gemm.with_word_matvec_stack_bytes(Some(budget));
                tuning::install(support::prepared_core(CoreTuning::from_selectors(
                    selectors,
                )))
                .unwrap();
                check::<65537>(4, 13, [false, false]);
                check::<4_294_967_291>(4, 8, [false, false]);
                check::<4_294_967_291>(4, 9, [false, true]);
                check::<4_294_967_291>(4, 13, [true, true]);
            },
            word_stack_zero_budget_uses_pack_for_both_products,
            {
                let mut selectors = CoreSelectors::CONSERVATIVE;
                selectors.gemm = selectors.gemm.with_word_matvec_stack_bytes(Some(0));
                tuning::install(support::prepared_core(CoreTuning::from_selectors(
                    selectors,
                )))
                .unwrap();
                // Scaling one column needs no intermediate vectors.
                check::<65537>(4, 1, [false, true]);
                check::<4_294_967_291>(4, 1, [false, true]);
                check::<65537>(4, 13, [true, true]);
                check::<4_294_967_291>(4, 8, [true, true]);
            },
            word_pack_drops_empty_box_on_unwind,
            {
                let mut selectors = CoreSelectors::CONSERVATIVE;
                selectors.gemm = selectors.gemm.with_panel_workspace_retention_bytes(Some(0));
                tuning::install(support::prepared_core(CoreTuning::from_selectors(
                    selectors,
                )))
                .unwrap();
                let (_, pack) = word_pack::<65537>(1, 1);
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pack.with_owned_buffers((1, 1), |_, _| panic!("unwind through the loan"))
                }));
                assert!(unwound.is_err());
                assert_eq!(word_pack_bytes(&pack), None);
            }
        );
    }

    /// A pack allocates buffers for the products above the stack bound only,
    /// sized by the product: the ordinary one holds no fused pair.
    #[cfg(feature = "simd")]
    #[test]
    fn word_pack_owns_only_the_buffers_its_products_need() {
        use crate::field::matrix::PackedMatvec;
        fn check<const P: u64>() {
            let limit = fp_word_stack_entries::<P>();
            let planes = fp_word_plane_count::<P>();
            let stack_top = [12, 24, 48, 96, 192, 384, 768, 1536]
                .into_iter()
                .rfind(|&c| c <= limit)
                .unwrap();
            // Fused entries `m + k` are on the stack, then above it with
            // ordinary entries `max(m, k)` still on it, then both above.
            for (m, k, owned) in [
                (1, stack_top - 1, [false, false]),
                (2, stack_top - 1, [false, true]),
                (stack_top - 1, 2, [false, true]),
                (2, stack_top + 1, [true, true]),
                (stack_top + 1, 2, [true, true]),
            ] {
                let (a, packed) = word_pack::<P>(m, k);
                let x: Vec<Fp<P>> = (0..k as u64).map(|i| Fp::new(P - 1 - i)).collect();
                let w: Vec<Fp<P>> = (0..m as u64).map(|i| Fp::new(P / 2 + i)).collect();
                let y: Vec<_> = a
                    .chunks_exact(k)
                    .map(|row| Fp::new(integer_dot(row, &x) as u64))
                    .collect();
                let t: Vec<_> = (0..k)
                    .map(|c| {
                        let col: Vec<_> = a.iter().skip(c).step_by(k).copied().collect();
                        Fp::new(integer_dot(&col, &w) as u64)
                    })
                    .collect();
                let mut out = vec![Fp::new(1); m];
                assert_eq!(word_pack_bytes(&packed), None);
                packed.matvec(&x, &mut out);
                assert_eq!(out, y, "P={P} {m}x{k}");
                let ordinary = [planes * k * size_of::<f64>(), m * size_of::<u32>()];
                assert_eq!(
                    word_pack_bytes(&packed),
                    owned[0].then_some(ordinary),
                    "P={P} {m}x{k}"
                );
                out.fill(Fp::new(1));
                let got = packed.matvec_and_transposed(&x, &w, &mut out).unwrap();
                assert_eq!((out, got), (y.clone(), t.clone()), "P={P} {m}x{k}");
                let fused = [
                    planes * (m + k) * size_of::<f64>(),
                    (m + k) * size_of::<u32>(),
                ];
                assert_eq!(
                    word_pack_bytes(&packed),
                    owned[1].then_some(fused),
                    "P={P} {m}x{k}"
                );

                // A product issued while the buffers are lent, and one whose
                // loan unwinds, leave them as they were.
                let mut out = vec![Fp::new(1); m];
                packed.with_owned_buffers((1, 1), |_, _| {
                    packed.matvec(&x, &mut out);
                    assert_eq!(out, y);
                    out.fill(Fp::new(1));
                    let got = packed.matvec_and_transposed(&x, &w, &mut out).unwrap();
                    assert_eq!((&out, &got), (&y, &t));
                });
                let before = word_pack_bytes(&packed).unwrap();
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    packed.with_owned_buffers((1, 1), |_, _| panic!("unwind through the loan"))
                }));
                assert!(unwound.is_err());
                assert_eq!(word_pack_bytes(&packed), Some(before));
                out.fill(Fp::new(1));
                let got = packed.matvec_and_transposed(&x, &w, &mut out).unwrap();
                assert_eq!((out, got), (y, t), "after unwind, P={P} {m}x{k}");
            }
        }
        check::<65537>();
        check::<4_294_967_291>();
    }

    #[test]
    fn test_prepack_matvec_boundary_lengths() {
        const BOUNDARY_LENS: &[usize] = &[0, 1, 3, 4, 5, 15, 16, 17, 63, 64, 65];
        check_prepack_matvec::<7>(BOUNDARY_LENS);
        check_prepack_matvec::<251>(BOUNDARY_LENS);
        check_prepack_matvec::<257>(BOUNDARY_LENS);
        check_prepack_matvec::<1009>(BOUNDARY_LENS);
        check_prepack_matvec::<32749>(BOUNDARY_LENS);
        check_prepack_matvec::<65521>(BOUNDARY_LENS);
        check_prepack_matvec::<65537>(BOUNDARY_LENS);
        check_prepack_matvec::<1_000_003>(BOUNDARY_LENS);
        check_prepack_matvec::<67_108_859>(BOUNDARY_LENS);
        check_prepack_matvec::<2_147_483_647>(BOUNDARY_LENS);
        check_prepack_matvec::<4_294_967_291>(BOUNDARY_LENS);
    }

    #[cfg(feature = "simd")]
    #[test]
    fn medium_matvec_uses_panels_only_for_reusable_full_row_groups() {
        use crate::field::matrix::{PackedMatvec, PackedMatvecRoute};
        use gf2_kernels_simd::fp_medium::{MediumPrimeFns, MEDIUM_ROW_PANEL_ROWS};
        use std::sync::OnceLock;

        let detected =
            gf2_kernels_simd::contract::require_detected("avx2", crate::simd::maybe_fp_medium());
        static FNS: OnceLock<MediumPrimeFns> = OnceLock::new();
        let fns = FNS.get_or_init(|| MediumPrimeFns {
            row_panel_fn: |_, _, _, out| out.fill(0),
            batch_dot_fn: |_, _, _| 1,
            ..*detected
        });
        const K: usize = 17;
        let x = [Fp::<257>::new(1); K];
        for m in [
            1,
            MEDIUM_ROW_PANEL_ROWS - 1,
            MEDIUM_ROW_PANEL_ROWS,
            MEDIUM_ROW_PANEL_ROWS + 1,
        ] {
            let packed = PackedFpMatrix::Medium {
                data: vec![1; m * K],
                m,
                k: K,
                fns,
            };
            let dot = medium_matvec_redc(1);
            let mut out = vec![Fp::new(0); m];
            packed.matvec_impl::<false, _>(&x, &mut out, PackedMatvecRoute::PerRow);
            assert_eq!(out, vec![dot; m], "one-shot m={m}");
            let handle: &dyn PackedMatvec<Fp<257>> = &packed;
            handle.matvec(&x, &mut out);
            let value = if m < MEDIUM_ROW_PANEL_ROWS {
                dot
            } else {
                Fp::new(0)
            };
            assert_eq!(out, vec![value; m], "reusable m={m}");
            assert!(handle.matvec_with_route(&x, &mut out, PackedMatvecRoute::Auto));
            assert_eq!(out, vec![value; m], "explicit auto m={m}");
            assert!(handle.matvec_with_route(&x, &mut out, PackedMatvecRoute::PerRow));
            assert_eq!(out, vec![dot; m], "forced per-row m={m}");
            assert!(handle.matvec_with_route(&x, &mut out, PackedMatvecRoute::RowPanel));
            assert_eq!(out, vec![Fp::new(0); m], "forced row-panel m={m}");
        }
    }

    fn check_small_prime_gemm_dispatch<const P: u64>(lens: &[usize]) {
        for &m in lens {
            for &k in lens {
                for &n in lens {
                    // Skip zero-dim cells: the dispatch contract is that
                    // `fp_small_try_gemm_classical` returns false for
                    // m==0 || k==0 || n==0 (caller already populated
                    // out with zeros for the m×n zero-matrix case).
                    if m == 0 || k == 0 || n == 0 {
                        let a: Vec<Fp<P>> = vec![Fp::<P>::new(0); m * k];
                        let bt: Vec<Fp<P>> = vec![Fp::<P>::new(0); n * k];
                        let mut out = vec![Fp::<P>::new(0); m * n];
                        let used = fp_small_try_gemm_classical::<P, _>(
                            crate::reference::Routes::AUTOMATIC,
                            &a,
                            &bt,
                            (m, k, n),
                            &mut out,
                            None,
                        );
                        assert!(!used, "zero-dim shape must return false");
                        continue;
                    }
                    let a: Vec<Fp<P>> = (0..(m * k) as u64)
                        .map(|i| Fp::<P>::new(i.wrapping_mul(1_000_003).wrapping_add(17)))
                        .collect();
                    let bt: Vec<Fp<P>> = (0..(n * k) as u64)
                        .map(|i| Fp::<P>::new(i.wrapping_mul(2_654_435_761).wrapping_add(11)))
                        .collect();
                    let mut out_ref = vec![Fp::<P>::new(0); m * n];
                    for i in 0..m {
                        for j in 0..n {
                            let mut acc = Fp::<P>::new(0);
                            for t in 0..k {
                                acc += a[i * k + t] * bt[j * k + t];
                            }
                            out_ref[i * n + j] = acc;
                        }
                    }
                    let mut out_simd = vec![Fp::<P>::new(0); m * n];
                    let used = fp_small_try_gemm_classical::<P, _>(
                        crate::reference::Routes::AUTOMATIC,
                        &a,
                        &bt,
                        (m, k, n),
                        &mut out_simd,
                        None,
                    );
                    assert!(
                        used,
                        "fp_small_try_gemm_classical must succeed on AVX2 host"
                    );
                    for i in 0..m {
                        for j in 0..n {
                            assert_eq!(
                                out_simd[i * n + j],
                                out_ref[i * n + j],
                                "gemm dispatch mismatch P={P} m={m} k={k} n={n} i={i} j={j}"
                            );
                        }
                    }
                    // Run a second time with the SAME shape on one lent
                    // part to exercise the scratch reuse path.
                    let mut part = Default::default();
                    let mut out_simd2 = vec![Fp::<P>::new(0); m * n];
                    let _ = fp_small_try_gemm_classical::<P, _>(
                        crate::reference::Routes::AUTOMATIC,
                        &a,
                        &bt,
                        (m, k, n),
                        &mut out_simd2,
                        Some(&mut part),
                    );
                    let used2 = fp_small_try_gemm_classical::<P, _>(
                        crate::reference::Routes::AUTOMATIC,
                        &a,
                        &bt,
                        (m, k, n),
                        &mut out_simd2,
                        Some(&mut part),
                    );
                    assert!(used2);
                    assert_eq!(
                        out_simd, out_simd2,
                        "scratch reuse drift P={P} m={m} k={k} n={n}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_small_prime_gemm_dispatch_boundary_lengths() {
        const BOUNDARY_LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65, 128, 129];

        let published = published("avx2", crate::simd::maybe_fp_small());
        assert_against_reference::<7>("fp_small_try_gemm_classical", published, &|| {
            check_small_prime_gemm_dispatch::<7>(BOUNDARY_LENS)
        });
        assert_against_reference::<31>("fp_small_try_gemm_classical", published, &|| {
            check_small_prime_gemm_dispatch::<31>(BOUNDARY_LENS)
        });
        assert_against_reference::<251>("fp_small_try_gemm_classical", published, &|| {
            check_small_prime_gemm_dispatch::<251>(BOUNDARY_LENS)
        });
    }

    // These properties call the internal GEMM and matvec-packing entry points
    // and read the SIMD dispatch table to check when each path accepts input.
    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

        #[test]
        fn proptest_small_prime_gemm_boundary_fp251(
            m_idx in 0usize..10,
            k_idx in 0usize..10,
            n_idx in 0usize..10,
            seed in proptest::prelude::any::<u64>(),
        ) {
            const BOUNDARY_LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65, 128, 129];
            let m = BOUNDARY_LENS[m_idx];
            let k = BOUNDARY_LENS[k_idx];
            let n = BOUNDARY_LENS[n_idx];
            if m == 0 || k == 0 || n == 0 {
                let a: Vec<Fp<251>> = vec![Fp::<251>::new(0); m * k];
                let bt: Vec<Fp<251>> = vec![Fp::<251>::new(0); n * k];
                let mut out = vec![Fp::<251>::new(0); m * n];
                let used = fp_small_try_gemm_classical::<251, _>(crate::reference::Routes::AUTOMATIC,&a, &bt,(m, k, n), &mut out, None);
                proptest::prop_assert!(!used);
                return Ok(());
            }
            let mut rng = crate::rng::Lcg::new(seed);
            let mut draw = |len: usize| -> Vec<Fp<251>> {
                (0..len)
                    .map(|_| Fp::<251>::new(rng.next_u64() >> 32))
                    .collect()
            };
            let a = draw(m * k);
            let bt = draw(n * k);

            let reference = |out: &mut [Fp<251>]| {
                for i in 0..m {
                    for j in 0..n {
                        let mut acc = Fp::<251>::new(0);
                        for t in 0..k {
                            acc += a[i * k + t] * bt[j * k + t];
                        }
                        out[i * n + j] = acc;
                    }
                }
            };
            let accelerated = |out: &mut [Fp<251>]| {
                assert!(fp_small_try_gemm_classical::<251, _>(crate::reference::Routes::AUTOMATIC,&a, &bt,(m, k, n), out, None));
            };
            let mut implementations: Vec<Implementation<Fill<'_>>> =
                vec![Implementation::new("Fp<251> dot-product loop", &reference)];
            if published("avx2", crate::simd::maybe_fp_small()) {
                implementations.push(Implementation::new(
                    "fp_small_try_gemm_classical, P = 251",
                    &accelerated,
                ));
            }
            assert_each(&implementations, |gemm| {
                let mut out = vec![Fp::<251>::new(0); m * n];
                gemm(&mut out);
                for i in 0..m {
                    for j in 0..n {
                        let expected = integer_dot(&a[i * k..][..k], &bt[j * k..][..k]);
                        assert_eq!(u128::from(out[i * n + j].value()), expected, "({i}, {j})");
                    }
                }
            });
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        #[test]
        fn proptest_small_prime_prepack_matvec_boundary_fp251(
            m_idx in 0usize..8,
            k_idx in 0usize..8,
            seed in proptest::prelude::any::<u64>(),
        ) {
            const BOUNDARY_LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let m = BOUNDARY_LENS[m_idx];
            let k = BOUNDARY_LENS[k_idx];
            let mut rng = crate::rng::Lcg::new(seed);
            let mut draw = |len: usize| -> Vec<Fp<251>> {
                (0..len)
                    .map(|_| Fp::<251>::new(rng.next_u64() >> 32))
                    .collect()
            };
            let a = draw(m * k);
            let x = draw(k);

            let reference = |y: &mut [Fp<251>]| {
                for i in 0..m {
                    let mut acc = Fp::<251>::new(0);
                    for j in 0..k {
                        acc += a[i * k + j] * x[j];
                    }
                    y[i] = acc;
                }
            };
            // A zero dimension leaves the pack free to decline; the rows it
            // accepts hold the empty sum.
            let accelerated = |y: &mut [Fp<251>]| match fp_try_prepack_matvec::<251, _>(&a, m, k) {
                Some(packed) => packed.matvec(&x, y),
                None => assert!(m == 0 || k == 0, "declined a {m} x {k} matrix"),
            };
            let mut implementations: Vec<Implementation<Fill<'_>>> =
                vec![Implementation::new("Fp<251> dot-product loop", &reference)];
            if published("avx2", crate::simd::maybe_fp_small()) {
                implementations.push(Implementation::new(
                    "fp_try_prepack_matvec, P = 251",
                    &accelerated,
                ));
            }
            assert_each(&implementations, |matvec| {
                let mut y = vec![Fp::<251>::new(0); m];
                matvec(&mut y);
                for i in 0..m {
                    let expected = integer_dot(&a[i * k..][..k], &x);
                    assert_eq!(u128::from(y[i].value()), expected, "row {i}");
                }
            });
        }
    }

    fn check_generic_prime<const P: u64>() {
        let published = published("avx2", crate::simd::maybe_fp_generic());
        assert_against_reference::<P>("generic Montgomery vector operations", published, &|| {
            for &len in WORD_BOUNDARY_LENS {
                let a: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(1_000_003).wrapping_add(17)))
                    .collect();
                let b: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(2_000_033).wrapping_add(23)))
                    .collect();

                let got_add =
                    <Fp<P> as SimdVecOps>::try_simd_add_vec(&a, &b).expect("generic SIMD add");
                let got_sub =
                    <Fp<P> as SimdVecOps>::try_simd_sub_vec(&a, &b).expect("generic SIMD sub");
                let got_mul =
                    <Fp<P> as SimdVecOps>::try_simd_mul_vec(&a, &b).expect("generic SIMD mul");

                for i in 0..len {
                    assert_eq!(got_add[i], a[i] + b[i], "add P={P}, len={len}, i={i}");
                    assert_eq!(got_sub[i], a[i] - b[i], "sub P={P}, len={len}, i={i}");
                    assert_eq!(got_mul[i], a[i] * b[i], "mul P={P}, len={len}, i={i}");
                }
            }
        });
    }

    #[test]
    fn generic_simd_matches_scalar_for_proof_suite_primes() {
        check_generic_prime::<3>();
        check_generic_prime::<5>();
        check_generic_prime::<7>();
        check_generic_prime::<11>();
        check_generic_prime::<13>();
        check_generic_prime::<17>();
        check_generic_prime::<2_147_483_629>();
        check_generic_prime::<2_305_843_009_213_693_907>();
        check_generic_prime::<9_223_372_036_854_775_783>();

        check_small_prime::<7>();
        check_small_prime::<31>();
        check_small_prime::<251>();
    }

    fn check_small_prime<const P: u64>() {
        let published = published("avx2", crate::simd::maybe_fp_small());
        assert_against_reference::<P>("small-prime vector operations", published, &|| {
            for &len in WORD_BOUNDARY_LENS {
                let a: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(1_000_003).wrapping_add(17)))
                    .collect();
                let b: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(2_000_033).wrapping_add(23)))
                    .collect();

                let got_add =
                    <Fp<P> as SimdVecOps>::try_simd_add_vec(&a, &b).expect("small SIMD add");
                let got_sub =
                    <Fp<P> as SimdVecOps>::try_simd_sub_vec(&a, &b).expect("small SIMD sub");
                let got_mul =
                    <Fp<P> as SimdVecOps>::try_simd_mul_vec(&a, &b).expect("small SIMD mul");

                for i in 0..len {
                    assert_eq!(got_add[i], a[i] + b[i], "add P={P}, len={len}, i={i}");
                    assert_eq!(got_sub[i], a[i] - b[i], "sub P={P}, len={len}, i={i}");
                    assert_eq!(got_mul[i], a[i] * b[i], "mul P={P}, len={len}, i={i}");
                }
            }
        });
    }

    fn check_medium_prime<const P: u64>() {
        let published = published("avx2", crate::simd::maybe_fp_medium());
        assert_against_reference::<P>("medium-prime vector operations", published, &|| {
            let mut lens = [WORD_BOUNDARY_LENS, &[15, 16, 17]].concat();
            lens.sort_unstable();
            // The buffers outlive a length, and a longer input precedes a shorter one.
            let descending: Vec<usize> = lens.iter().rev().copied().collect();
            let (mut scratch_a, mut scratch_b) = (Vec::<u16>::new(), Vec::<u16>::new());
            let (mut packed_a, mut packed_b) = (Vec::<u16>::new(), Vec::<u16>::new());
            for len in lens.into_iter().chain(descending) {
                let a: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(1_000_003).wrapping_add(17)))
                    .collect();
                let b: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(2_000_033).wrapping_add(23)))
                    .collect();

                let got_add =
                    <Fp<P> as SimdVecOps>::try_simd_add_vec(&a, &b).expect("medium SIMD add");
                let got_sub =
                    <Fp<P> as SimdVecOps>::try_simd_sub_vec(&a, &b).expect("medium SIMD sub");
                let got_mul =
                    <Fp<P> as SimdVecOps>::try_simd_mul_vec(&a, &b).expect("medium SIMD mul");

                for i in 0..len {
                    assert_eq!(got_add[i], a[i] + b[i], "add P={P}, len={len}, i={i}");
                    assert_eq!(got_sub[i], a[i] - b[i], "sub P={P}, len={len}, i={i}");
                    assert_eq!(got_mul[i], a[i] * b[i], "mul P={P}, len={len}, i={i}");
                }

                let mut expected = Fp::<P>::new(0);
                for i in 0..len {
                    expected += a[i] * b[i];
                }
                let got_dot =
                    fp_medium_try_dot_product::<P, _>(&a, &b, &mut scratch_a, &mut scratch_b);
                assert_eq!(got_dot, Some(expected), "dot P={P}, len={len}");

                fp_medium_try_pack_u16(&a, &mut packed_a).expect("medium SIMD pack");
                fp_medium_try_pack_u16(&b, &mut packed_b).expect("medium SIMD pack");
                let got_packed = fp_medium_try_dot_packed::<P, _>(&packed_a, &packed_b);
                assert_eq!(got_packed, Some(expected), "packed dot P={P}, len={len}");
            }
        });
    }

    #[test]
    fn medium_simd_matches_scalar_word_boundaries() {
        // The largest prime in the dispatch range.
        check_medium_prime::<65521>();
        // Sweep across the dispatch range (P ∈ (251, 65535]) to verify
        // Barrett reduction generality. GF(257) is the smallest in-range
        // prime; GF(509)/GF(1009)/GF(8191)/GF(32749) span small/large ends.
        check_medium_prime::<257>();
        check_medium_prime::<509>();
        check_medium_prime::<1009>();
        check_medium_prime::<8191>();
        check_medium_prime::<32749>();
    }

    #[test]
    #[cfg(feature = "simd")]
    fn generic_montgomery_guard_excludes_unsupported_moduli() {
        // `Fp<P>` itself rejects `P > 2^63`, but keep the SIMD guard equally
        // strict so this private dispatch layer can never reach the AVX2
        // Montgomery kernel's `modulus <= 2^63` assertion for out-of-range
        // const parameters.
        assert!(!fp_generic_enabled::<2>());
        assert!(!fp_generic_enabled::<{ (1u64 << 63) + 25 }>());
    }

    /// Guards the dispatch-order invariant: the `if P == M31` branch of
    /// `<Fp<P> as SimdVecOps>::try_simd_mul_vec` is reachable on AVX2 hosts
    /// and, at every word-boundary length, the SIMD-batched Mersenne31
    /// multiply matches the scalar element-wise product bit-exactly.
    #[test]
    fn m31_simd_mul_matches_scalar_across_boundary_lens() {
        const P: u64 = M31;

        let published = published("avx2", crate::simd::maybe_mersenne());
        assert_against_reference::<P>("Mersenne-31 try_simd_mul_vec", published, &|| {
            for &len in WORD_BOUNDARY_LENS {
                let a: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(2_654_435_761).wrapping_add(11)))
                    .collect();
                let b: Vec<Fp<P>> = (0..len as u64)
                    .map(|i| Fp::<P>::new(i.wrapping_mul(40_503).wrapping_add(7)))
                    .collect();

                let got = <Fp<P> as SimdVecOps>::try_simd_mul_vec(&a, &b)
                    .expect("M31 dispatch must yield Some on AVX2 host");
                assert_eq!(
                    got.len(),
                    len,
                    "len mismatch on M31 SIMD multiply, len={len}",
                );

                for i in 0..len {
                    let expected = a[i] * b[i];
                    assert_eq!(
                        got[i], expected,
                        "M31 SIMD multiply diverges from scalar at len={len}, i={i}",
                    );
                }
            }
        });
    }

    #[test]
    #[cfg(feature = "simd")]
    fn specialized_primes_do_not_use_generic_montgomery_path() {
        assert!(!fp_generic_enabled::<65537>());
        assert!(!fp_generic_enabled::<{ (1u64 << 31) - 1 }>());
        assert!(!fp_generic_enabled::<{ (1u64 << 61) - 1 }>());
        // Medium primes route to the dedicated u16 Barrett kernel, not the
        // 64-bit generic Montgomery path.
        assert!(!fp_generic_enabled::<65521>());
        assert!(!fp_generic_enabled::<257>());
        assert!(!fp_generic_enabled::<32749>());

        let a65537 = [Fp::<65537>::new(3), Fp::<65537>::new(5)];
        let b65537 = [Fp::<65537>::new(7), Fp::<65537>::new(11)];
        if published("avx2", crate::simd::maybe_fp65537()) {
            assert!(<Fp<65537> as SimdVecOps>::try_simd_mul_vec(&a65537, &b65537).is_some());
        }

        let m31_a = [Fp::<{ (1u64 << 31) - 1 }>::new(3)];
        let m31_b = [Fp::<{ (1u64 << 31) - 1 }>::new(7)];
        if published("avx2", crate::simd::maybe_mersenne()) {
            let got = <Fp<{ (1u64 << 31) - 1 }> as SimdVecOps>::try_simd_mul_vec(&m31_a, &m31_b)
                .expect("M31 SIMD multiply");
            assert_eq!(got, vec![m31_a[0] * m31_b[0]]);
        }

        let m61_a = [Fp::<{ (1u64 << 61) - 1 }>::new(3)];
        let m61_b = [Fp::<{ (1u64 << 61) - 1 }>::new(7)];
        assert!(
            <Fp<{ (1u64 << 61) - 1 }> as SimdVecOps>::try_simd_mul_vec(&m61_a, &m61_b).is_none()
        );
    }
}

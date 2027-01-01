//! Extension-field matrix product through base-field products.
//!
//! An `m × k` matrix $A$ over an extension carrier of relative degree $d$
//! splits into coefficient panels $A = \sum_{i<d} A_i t^i$ over the
//! carrier's immediate base field, and likewise $B = \sum_{j<d} B_j t^j$.
//! [`panel_gemm`] uses evaluation/interpolation or Karatsuba according to its
//! documented selection rule; [`base_product_count`] gives the Karatsuba
//! count. Interpolation and reduction by the actual monic modulus form one
//! matrix over the immediate base field. Each base
//! product re-enters [`crate::field::matrix::gemm`], so towers recurse,
//! except that compact evaluation over a byte-lane prime base runs the base
//! field's row-panel kernel on byte residues directly.
//!
//! [`crate::field::matrix::gemm`] takes this route for every
//! [`PanelCarrier`] once `m · k · n` reaches [`structural_min_volume`];
//! [`crate::field::matrix::gemm_with_panel_threshold`] overrides the
//! threshold or forces the generic per-cell route. The fused view update,
//! its implicit-diagonal variant and the view product use the same threshold
//! through their `*_with_panel_threshold` entries in
//! [`crate::field::matrix`]. Their gather reads the `MatrixLike` operands
//! directly into coefficient panels.
//!
//! Builds under `cfg(verify_lean)` compile the route out, keeping only
//! [`PanelThreshold`] and the declining default of the `FiniteField` hook
//! `try_panel_gemm`.

#[cfg(not(verify_lean))]
use crate::field::expr::{add_slices, extend_with_sums, sub_slices};
#[cfg(not(verify_lean))]
use crate::field::matrix::{
    gemm_nonempty_into, FieldMatrix, MatViewMut, QuietObservations, RecordObservations,
};
#[cfg(not(verify_lean))]
use crate::field::packed_powers::{coordinates, with_coordinates, PackedPowers, PowerCoordinates};
#[cfg(not(verify_lean))]
use crate::field::resources::ResourcePolicy;
#[cfg(not(verify_lean))]
use crate::field::resources::{PackedTable, StoredTable};
#[cfg(not(verify_lean))]
use crate::field::vec::{clone_slice, scale_slice, FieldVec};
use crate::field::FiniteField;
#[cfg(not(verify_lean))]
use crate::matrix_like::MatrixLike;
#[cfg(not(verify_lean))]
use crate::reference::Routes;
#[cfg(not(verify_lean))]
use std::borrow::Cow;

/// Whole-product dispatch information returned by [`crate::field::FiniteField::gemm_capability`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GemmCapability {
    /// Opt into contiguous classical products and blocked solves.
    pub classical: bool,
    /// Offer the row-major product before transposing a view. The hook
    /// makes the final decision, independently of blocked solve eligibility.
    pub row_major: bool,
    /// Additional transposed kernel for overwrite products only. Does
    /// not enable scaled updates or blocked solves.
    pub overwrite_transposed: bool,
    /// Offer coefficient panels before allocating extension-element scratch.
    pub panels: bool,
    /// Carrier elements per vector of the owned product's kernel, the output
    /// cells of one register block for a register-blocked scalar kernel, or
    /// 1 for scalar dot products, including packed byte dots. Panel carriers
    /// report 1: their base coefficients supply the lane width for the panel
    /// threshold.
    pub lane_width: usize,
    /// The field's own whole product takes a subcubic route at this shape.
    pub subcubic: bool,
}

impl GemmCapability {
    pub(crate) const PER_CELL: Self = Self {
        classical: false,
        row_major: false,
        overwrite_transposed: false,
        panels: false,
        lane_width: 1,
        subcubic: false,
    };
}

/// Byte residues of a prime field below 256 and the row-panel product its
/// whole product runs, returned by [`FiniteField::compact_residues`].
///
/// Left operands are encoded as residues `c·x mod p` for a unit `c` fixed by
/// the field's storage, right operands as canonical residues, so a product
/// and any sum of products weighted by canonical residues carry the scale
/// `c` that [`Self::decode`] removes.
#[doc(hidden)]
#[cfg(not(verify_lean))]
pub struct CompactResidues<B> {
    /// The choices that [`Self::encode_right`] and [`Self::multiply`] take.
    pub choice: Routes,
    /// The characteristic `p`, an odd prime at most 251.
    pub modulus: u8,
    /// Byte lanes per vector of [`Self::multiply`], 1 for scalar dots.
    pub lane_width: usize,
    /// The canonical residue of an element.
    pub residue: fn(&B) -> u8,
    /// Writes the left residues of a row-major slice.
    pub encode_left: fn(&[B], &mut [u8]),
    /// Writes the canonical residues of a row-major `k × n` slice, given as
    /// `(choice, values, k, n, bytes)`, transposed to row-major `n × k`.
    pub encode_right: fn(Routes, &[B], usize, usize, &mut [u8]),
    /// `dest ← left · rightᵀ mod p` for row-major `m × k` left and `n × k`
    /// right residues, given as `(choice, left, right, (m, k, n), dest)`.
    pub multiply: CompactMultiply,
    /// Runs the closure with the thread's byte and `u16` buffers, for a product
    /// that holds no loan.
    pub buffers: CompactBuffers,
    /// The elements whose scaled residues are the given sums modulo `p`.
    pub decode: fn(&[u16], &mut [B]),
}

#[cfg(not(verify_lean))]
impl<B> std::fmt::Debug for CompactResidues<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompactResidues")
            .field("modulus", &self.modulus)
            .field("lane_width", &self.lane_width)
            .finish_non_exhaustive()
    }
}

/// The row-panel product of [`CompactResidues::multiply`].
#[cfg(not(verify_lean))]
pub(crate) type CompactMultiply = fn(Routes, &[u8], &[u8], (usize, usize, usize), &mut [u8]);

/// The buffer loan of [`CompactResidues::buffers`].
#[cfg(not(verify_lean))]
pub(crate) type CompactBuffers = fn(&mut dyn FnMut(&mut Vec<u8>, &mut Vec<u16>));

/// An extension carrier whose elements are $d$ coefficients over an
/// immediate base field modulo a monic modulus, the shape [`panel_gemm`]
/// splits into base-field panels.
#[cfg(not(verify_lean))]
pub trait PanelCarrier: FiniteField {
    /// The immediate base field of the coefficients.
    type Base: FiniteField;

    /// The relative degree $d$ of `self`'s field over [`Self::Base`].
    fn relative_degree(&self) -> usize;

    /// The coefficient of $t^i$ in `self`, constant first.
    ///
    /// # Panics
    ///
    /// Panics if `index >= self.relative_degree()`.
    fn coefficient(&self, index: usize) -> &Self::Base;

    /// The coefficient $f_i$ of the monic modulus
    /// $t^d + \sum_{i<d} f_i t^i$ of `self`'s field.
    ///
    /// # Panics
    ///
    /// Panics if `index >= self.relative_degree()`.
    fn modulus_coefficient(&self, index: usize) -> Self::Base;

    /// The element of `template`'s field whose coefficient of $t^i$ is
    /// `coefficients[i]`, constant first.
    ///
    /// `coefficients` holds exactly `d = template.relative_degree()`
    /// reduced representatives. Precondition, not checked: every
    /// coefficient belongs to `template`'s base field; a coefficient from
    /// another base field gives unspecified results.
    ///
    /// # Panics
    ///
    /// Panics if `coefficients.len() != template.relative_degree()`.
    fn from_coefficients_unchecked(template: &Self, coefficients: &[Self::Base]) -> Self;

    /// Panics exactly when the field arithmetic of `self` and `other`
    /// would; a carrier whose type fixes its field keeps the default no-op.
    #[inline]
    fn assert_same_field(&self, other: &Self) {
        let _ = other;
    }
}

/// The size threshold of the panel route in
/// [`crate::field::matrix::gemm_with_panel_threshold`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelThreshold {
    /// The structural default [`structural_min_volume`].
    Structural,
    /// The fused-entry structural default, which also requires a base-field
    /// whole-product kernel. Internal use only.
    #[doc(hidden)]
    FusedStructural,
    /// Take the panel route when `m · k · n` is at least this volume; `0`
    /// forces it at every non-empty shape.
    MinVolume(usize),
    /// Force Karatsuba panels at every non-empty shape.
    Karatsuba,
    /// Force evaluation/interpolation panels at every non-empty shape.
    /// Panics when the prime subfield supplies fewer than `2d - 2` points.
    EvaluationInterpolation,
    /// Force the generic per-cell route.
    Generic,
}

impl PanelThreshold {
    pub(crate) const fn for_fused_entry(self) -> Self {
        match self {
            Self::Structural => Self::FusedStructural,
            other => other,
        }
    }
}

/// The base-product algorithm of a coefficient-panel product.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelAlgorithm {
    /// Recursive Karatsuba, using [`base_product_count`]`(d)` products.
    Karatsuba,
    /// Evaluation at prime-subfield points and infinity, using `2d - 1` products.
    EvaluationInterpolation,
}

/// One product of a [`PanelProductBatch`] and the storage it may use.
#[doc(hidden)]
#[cfg(not(verify_lean))]
#[derive(Debug)]
pub struct PanelProduct<'a, B: FiniteField> {
    /// The left factor. The batch may take the storage of an owned factor
    /// for a result, leaving an empty matrix.
    pub left: Cow<'a, FieldMatrix<B>>,
    /// The right factor, under the same rule.
    pub right: Cow<'a, FieldMatrix<B>>,
    /// Storage of any shape for a result, taken by the batch.
    pub out: Option<FieldMatrix<B>>,
    /// Storage of any shape for the transposed right factor, kept by the batch.
    pub transpose: Option<FieldMatrix<B>>,
}

#[cfg(not(verify_lean))]
impl<'a, B: FiniteField> PanelProduct<'a, B> {
    /// The product of two borrowed factors, without storage.
    pub fn new(left: &'a FieldMatrix<B>, right: &'a FieldMatrix<B>) -> Self {
        Self {
            left: Cow::Borrowed(left),
            right: Cow::Borrowed(right),
            out: None,
            transpose: None,
        }
    }
}

/// Computes one base GEMM per product and returns results in order. The flag
/// enables dispatch observations for the individual products. With lent
/// parts, one per product, each product runs on its own parts alone.
#[doc(hidden)]
#[cfg(not(verify_lean))]
pub type PanelProductBatch<B> = fn(
    Routes,
    &mut [PanelProduct<'_, B>],
    bool,
    Option<&mut [ProductParts]>,
) -> Vec<FieldMatrix<B>>;

/// Evaluates both operands, runs the base GEMM batch on the lent parts, one
/// per evaluation point, and folds the products. Returns the number of base
/// products.
#[doc(hidden)]
#[cfg(not(verify_lean))]
pub type PanelEvaluationBatch<B> = fn(
    Routes,
    &mut PanelWorkspace<B>,
    &B,
    PanelProductBatch<B>,
    bool,
    Option<&mut [ProductParts]>,
) -> usize;

#[cfg(not(verify_lean))]
struct ConcurrentProducts<B: FiniteField> {
    multiply: PanelProductBatch<B>,
    limit: usize,
    minimum: usize,
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> ConcurrentProducts<B> {
    fn width(&self, pairs: usize) -> Option<usize> {
        let width = pairs.min(self.limit);
        (width >= self.minimum).then_some(width)
    }
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
fn terminal_group_width(d: usize) -> usize {
    match d {
        0..=3 => base_product_count(d),
        _ => terminal_group_width(d.div_ceil(2)).max(terminal_group_width(d / 2)),
    }
}

#[cfg(not(verify_lean))]
fn l2() -> usize {
    crate::tuning::host_caches().l2
}

/// Whether point evaluation and folding use the pool: the larger base
/// operand panel reaches private L2 by default.
#[cfg(not(verify_lean))]
fn pooled_evaluation<B>(
    choice: Routes,
    (m, k, n): (usize, usize, usize),
    private_l2: impl FnOnce() -> usize,
) -> bool {
    let bytes = m.max(n).saturating_mul(k).saturating_mul(size_of::<B>());
    bytes
        >= choice
            .panel_schedule
            .min_transform_bytes
            .value()
            .unwrap_or_else(private_l2)
}

#[cfg(not(verify_lean))]
fn concurrent_kernel<B: FiniteField>(
    choice: Routes,
    d: usize,
    algorithm: PanelAlgorithm,
    shape: (usize, usize, usize),
) -> Option<ConcurrentProducts<B>> {
    #[cfg(feature = "parallel")]
    {
        let multiply = B::CONCURRENT_PANEL_PRODUCTS?;
        let forced = choice.panel_schedule;
        let minimum = forced.min_products.value().unwrap_or(2).max(2);
        let recursive = algorithm == PanelAlgorithm::Karatsuba && d > 2;
        let products = match algorithm {
            PanelAlgorithm::EvaluationInterpolation => 2 * d - 1,
            PanelAlgorithm::Karatsuba => terminal_group_width(d),
        };
        let cap = match choice.panel_batch_cap {
            crate::reference::PanelBatchCap::AtMost(cap) if recursive => cap.get().min(products),
            _ => products,
        };
        if cap < minimum {
            return None;
        }
        if recursive {
            let (m, k, n) = shape;
            let lanes = B::gemm_capability(choice, m, k, n).lane_width.max(1);
            let chunks = m.saturating_mul(n).saturating_mul(k.div_ceil(lanes));
            let grain = forced.recursive_grain.value().unwrap_or_else(|| {
                (crate::tuning::host_caches().l2 / std::mem::size_of::<B>().max(1)).max(1)
            });
            if chunks < grain {
                return None;
            }
        }
        let workers = rayon::current_num_threads();
        if cap.min(workers) < minimum {
            return None;
        }
        // Below two workers per product, an uneven split leaves either
        // a partial final wave or idle workers in every product. Give each
        // product the whole pool only if its row chunks can fill it.
        #[cfg(feature = "simd")]
        if d == 2
            && algorithm == PanelAlgorithm::Karatsuba
            && minimum == 2
            && workers / products < 2
            && !workers.is_multiple_of(products)
            && crate::gfp::simd_ops::m31_rows_fill_pool::<B>(choice, shape, workers)
        {
            return None;
        }
        Some(ConcurrentProducts {
            multiply,
            limit: cap,
            minimum,
        })
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = (choice, d, algorithm, shape);
        None
    }
}

/// The route [`crate::field::matrix::gemm`] takes for a carrier and shape,
/// as reported by [`panel_route`]. A shape with an empty dimension takes
/// neither: `gemm` returns its empty or zero result before dispatch, and
/// [`panel_route`] reports [`PanelRoute::Generic`] for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(not(verify_lean))]
pub enum PanelRoute {
    /// Per-cell dot products of extension elements.
    Generic,
    /// Coefficient panels over the base field.
    Panels {
        /// The relative degree `d` of the carrier.
        relative_degree: usize,
        /// The number of base-field products for `algorithm`.
        base_products: usize,
        /// The selected base-product algorithm.
        algorithm: PanelAlgorithm,
        /// Whether evaluation keeps the coefficient panels as byte residues
        /// of the base field's row-panel product (see [`panel_gemm`]).
        compact: bool,
        /// Whether independent products are submitted together to the current pool.
        concurrent: bool,
    },
}

/// The number $K(d)$ of base products Karatsuba spends on relative
/// degree `d`: $K(0) = 0$, $K(1) = 1$, $K(2) = 3$, $K(3) = 6$ and
/// $K(d) = 2K(\lceil d/2 \rceil) + K(\lfloor d/2 \rfloor)$ for $d \ge 4$.
#[must_use]
#[cfg(not(verify_lean))]
pub fn base_product_count(d: usize) -> usize {
    match d {
        0..=1 => d,
        2 => 3,
        3 => 6,
        _ => 2 * base_product_count(d.div_ceil(2)) + base_product_count(d / 2),
    }
}

/// The structural default volume threshold of the panel route over base
/// field `B` at relative degree `d` and shape `m × k` by `k × n`:
/// $\lceil L E / d^2 \rceil$, for the lane width $L$ of the base field's
/// whole-product kernel at that shape
/// ([`FiniteField::gemm_capability`], 1 for a scalar product) and the
/// L1d capacity $E$ in base elements, from [`crate::tuning::host_caches`].
///
/// The generic route spends at least $d^2$ base products per extension
/// product for a schoolbook carrier, the exact count depending on the
/// carrier's multiplication, so a product of volume $mkn$ costs it at least
/// $d^2 mkn$ base products. The panel
/// route adds the gather, the Karatsuba operand sums and recombination, the
/// fold and the scatter, $O(K(d)(mk + kn) + d^2 mn)$ base-field operations,
/// which the base products amortise once they exceed one L1d-resident
/// operand per kernel lane, $L E$. With 32 KiB of L1d, 8-byte `Fp` storage
/// and $d = 2$, a 32-lane byte kernel gives $32 \cdot 4096 / 4 = 32^3$, the
/// eight-lane Mersenne31 kernel $8 \cdot 4096 / 4 = 8192$, the four-cell
/// register-blocked kernel of a 62-bit Montgomery prime $4 \cdot 4096 / 4 = 4096$,
/// and a per-cell scalar base $4096 / 4 = 1024$.
#[must_use]
#[cfg(not(verify_lean))]
pub fn structural_min_volume<B: FiniteField>(d: usize, m: usize, k: usize, n: usize) -> usize {
    structural_min_volume_dispatch::<B>(Routes::AUTOMATIC, d, m, k, n)
}

#[cfg(not(verify_lean))]
pub(crate) fn structural_min_volume_dispatch<B: FiniteField>(
    choice: Routes,
    d: usize,
    m: usize,
    k: usize,
    n: usize,
) -> usize {
    let elements = crate::tuning::host_caches().l1d / std::mem::size_of::<B>().max(1);
    (B::gemm_capability(choice, m, k, n).lane_width.max(1) * elements.max(1))
        .div_ceil((d * d).max(1))
}

/// Reports the route [`crate::field::matrix::gemm_with_panel_threshold`]
/// takes for an `m × k` by `k × n` product of elements of `sample`'s field
/// under `threshold`: [`PanelRoute::Generic`] for a shape with an empty
/// dimension and under [`PanelThreshold::Generic`], otherwise
/// [`PanelRoute::Panels`] exactly when `m · k · n` reaches the threshold.
#[must_use]
#[cfg(not(verify_lean))]
pub fn panel_route<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
) -> PanelRoute {
    panel_route_with_policy(Routes::AUTOMATIC, sample, m, k, n, threshold, false)
}

/// Reports the panel route available to a fused view update for `sample` and
/// shape `m × k` by `k × n`. Under `Structural`, it admits panels only when
/// the immediate base has a classical GEMM hook, a lane width greater than
/// one, or a panel kernel. The base kernel amortises gather, Karatsuba
/// recombination and fold costs. `MinVolume` and `Generic` remain caller overrides.
#[must_use]
#[cfg(not(verify_lean))]
pub fn fused_panel_route<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
) -> PanelRoute {
    panel_route_with_policy(Routes::AUTOMATIC, sample, m, k, n, threshold, true)
}

#[cfg(not(verify_lean))]
pub(crate) fn panel_route_with_policy<F: PanelCarrier>(
    choice: Routes,
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
    fused: bool,
) -> PanelRoute {
    let Some(forced) = panel_admission(choice, sample, m, k, n, threshold, fused) else {
        return PanelRoute::Generic;
    };
    let Selection { algorithm, compact } =
        select_algorithm(choice, sample, (m, k, n), forced, &mut None);
    let d = sample.relative_degree();
    PanelRoute::Panels {
        relative_degree: d,
        concurrent: concurrent_kernel::<F::Base>(choice, d, algorithm, (m, k, n)).is_some()
            && (compact.is_none() || pooled_evaluation::<F::Base>(choice, (m, k, n), l2)),
        base_products: match algorithm {
            PanelAlgorithm::Karatsuba => base_product_count(d),
            PanelAlgorithm::EvaluationInterpolation => 2 * d - 1,
        },
        algorithm,
        compact: compact.is_some(),
    }
}

/// A selected base-product algorithm and, for evaluation, the byte residues
/// of a compact product.
#[cfg(not(verify_lean))]
struct Selection<B> {
    algorithm: PanelAlgorithm,
    compact: Option<CompactResidues<B>>,
}

/// Whether `threshold` admits the panel route at this shape and, if so, the
/// algorithm it forces.
#[cfg(not(verify_lean))]
fn panel_admission<F: PanelCarrier>(
    choice: Routes,
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
    fused: bool,
) -> Option<Option<PanelAlgorithm>> {
    if m == 0 || k == 0 || n == 0 {
        return None;
    }
    let d = sample.relative_degree();
    if fused && !F::gemm_capability(choice, m, k, n).panels {
        return None;
    }
    if fused
        && matches!(
            threshold,
            PanelThreshold::Structural | PanelThreshold::FusedStructural
        )
    {
        let capability = F::Base::gemm_capability(choice, m, k, n);
        if capability.lane_width <= 1 && !capability.classical && !capability.panels {
            return None;
        }
    }
    let min_volume = match threshold {
        PanelThreshold::Structural | PanelThreshold::FusedStructural => {
            structural_min_volume_dispatch::<F::Base>(choice, d, m, k, n)
        }
        PanelThreshold::MinVolume(volume) => volume,
        PanelThreshold::Karatsuba | PanelThreshold::EvaluationInterpolation => 0,
        PanelThreshold::Generic => return None,
    };
    let volume = m.saturating_mul(k).saturating_mul(n);
    (volume >= min_volume).then_some(match threshold {
        PanelThreshold::Karatsuba => Some(PanelAlgorithm::Karatsuba),
        PanelThreshold::EvaluationInterpolation => Some(PanelAlgorithm::EvaluationInterpolation),
        _ => None,
    })
}

// Repeated addition avoids imposing a representation or an integer conversion
// on FiniteField::Characteristic. The first repeated point is zero again.
#[cfg(not(verify_lean))]
fn has_evaluation_points<F: PanelCarrier>(sample: &F) -> bool {
    let mut point = sample.coefficient(0).zero_like();
    let one = point.one_like();
    for i in 0..2 * sample.relative_degree().saturating_sub(1) {
        if i > 0 && point.is_zero() {
            return false;
        }
        point += &one;
    }
    true
}

#[cfg(not(verify_lean))]
fn select_algorithm<F: PanelCarrier>(
    choice: Routes,
    sample: &F,
    shape: (usize, usize, usize),
    forced: Option<PanelAlgorithm>,
    plan: &mut Option<CompactPlan>,
) -> Selection<F::Base> {
    let evaluation = |compact| Selection {
        algorithm: PanelAlgorithm::EvaluationInterpolation,
        compact,
    };
    match forced {
        Some(PanelAlgorithm::Karatsuba) => Selection {
            algorithm: PanelAlgorithm::Karatsuba,
            compact: None,
        },
        Some(PanelAlgorithm::EvaluationInterpolation) => {
            assert!(
                has_evaluation_points(sample),
                "evaluation/interpolation needs 2d - 2 distinct prime-subfield points"
            );
            evaluation(compact_residues(choice, sample, shape))
        }
        None if sample.relative_degree() >= 3
            && has_evaluation_points(sample)
            && F::Base::gemm_capability(choice, shape.0, shape.1, shape.2).lane_width <= 4 =>
        {
            evaluation(compact_residues(choice, sample, shape))
        }
        // Degree two has K(2) = 2d − 1 products, so evaluation saves none.
        None if sample.relative_degree() == 2 => Selection {
            algorithm: PanelAlgorithm::Karatsuba,
            compact: None,
        },
        None => match compact_residues(choice, sample, shape)
            .filter(|residues| compact_pays(sample, residues, shape, plan))
        {
            Some(residues) => evaluation(Some(residues)),
            None => Selection {
                algorithm: PanelAlgorithm::Karatsuba,
                compact: None,
            },
        },
    }
}

/// The byte residues of a compact evaluation product of `sample`'s field at
/// shape `(m, k, n)`: the immediate base reports a byte-lane row-panel
/// product at that shape, `p ≥ 2d − 2` supplies the finite points, and
/// every transform sum of residues below `p` fits a `u16` lane. An evaluated
/// operand sums `d` products of two residues and an interpolated and folded
/// coefficient `2d − 1`, so `(2d − 1)(p − 1)²` must not exceed `u16::MAX`.
#[cfg(not(verify_lean))]
fn compact_residues<F: PanelCarrier>(
    choice: Routes,
    sample: &F,
    (m, k, n): (usize, usize, usize),
) -> Option<CompactResidues<F::Base>> {
    let d = sample.relative_degree();
    if d < 2 || !has_evaluation_points(sample) {
        return None;
    }
    let residues = F::Base::compact_residues(choice, m, k, n)?;
    let largest = usize::from(residues.modulus).checked_sub(1)?.pow(2);
    (largest.checked_mul(2 * d - 1)? <= usize::from(u16::MAX)).then_some(residues)
}

/// Whether the base products compact evaluation saves over Karatsuba
/// outweigh its transforms, counted in vector operations of the base
/// kernel's register: `(K(d) − (2d − 1)) · m · n · ⌈k / L⌉` multiply-add
/// vectors for `L` byte lanes against `⌈(E (mk + kn) + R mn) / ⌈L / 2⌉⌉`
/// `u16` vectors. `E` counts the nonzero weights of the points other than
/// zero and infinity plus one reduction for each, and `R` the nonzero
/// weights of interpolation composed with the fold by the modulus.
#[cfg(not(verify_lean))]
fn compact_pays<F: PanelCarrier>(
    sample: &F,
    residues: &CompactResidues<F::Base>,
    (m, k, n): (usize, usize, usize),
    plan: &mut Option<CompactPlan>,
) -> bool {
    let d = sample.relative_degree();
    let lanes = residues.lane_width.max(1);
    let saved = base_product_count(d)
        .saturating_sub(2 * d - 1)
        .saturating_mul(m)
        .saturating_mul(n)
        .saturating_mul(k.div_ceil(lanes));
    // Each of the 2d − 3 points other than zero and infinity weighs all d
    // panels, each nonzero for p ≥ 2d − 2, then reduces once.
    let evaluation = ((2 * d - 3) * (d + 1))
        .saturating_mul(m.saturating_mul(k).saturating_add(k.saturating_mul(n)));
    let vector = |terms: usize| terms.div_ceil(lanes.div_ceil(2));
    if saved < vector(evaluation) {
        return false;
    }
    let recombination = compact_plan(sample, residues, plan).recombination_terms;
    saved >= vector(evaluation.saturating_add(recombination.saturating_mul(m.saturating_mul(n))))
}

/// Reusable planes and the right transposes of the base kernels, one for the
/// serial products and one per product of the widest batch.
#[cfg(not(verify_lean))]
struct PanelBuffers<B: FiniteField> {
    free: Vec<FieldMatrix<B>>,
    transpose: Option<FieldMatrix<B>>,
    batch_transposes: Vec<Option<FieldMatrix<B>>>,
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> Default for PanelBuffers<B> {
    fn default() -> Self {
        Self {
            free: Vec::new(),
            transpose: None,
            batch_transposes: Vec::new(),
        }
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> PanelBuffers<B> {
    /// Runs `multiply` with idle planes as its result and transpose storage
    /// and reclaims the owned factors and storage it leaves.
    fn batch<'a>(
        &mut self,
        choice: Routes,
        multiply: PanelProductBatch<B>,
        factors: impl ExactSizeIterator<Item = PanelProduct<'a, B>>,
        record_observations: bool,
        parts: Option<&mut [ProductParts]>,
    ) -> Vec<FieldMatrix<B>> {
        if self.batch_transposes.len() < factors.len() {
            self.batch_transposes.resize_with(factors.len(), || None);
        }
        let mut products: Vec<_> = factors.collect();
        for (i, product) in products.iter_mut().enumerate() {
            product.out = self.take(product.left.rows(), product.right.cols());
            product.transpose = self.batch_transposes[i].take();
        }
        let results = multiply(choice, &mut products, record_observations, parts);
        for (product, slot) in products.into_iter().zip(&mut self.batch_transposes) {
            *slot = product.transpose;
            self.free.extend(product.out);
            for factor in [product.left, product.right] {
                match factor {
                    Cow::Owned(plane) if !plane.is_empty() => self.free.push(plane),
                    _ => {}
                }
            }
        }
        results
    }

    /// The smallest idle plane that holds `rows × cols` entries, otherwise the
    /// largest one, so that repeating the products of a call regrows none.
    fn take(&mut self, rows: usize, cols: usize) -> Option<FieldMatrix<B>> {
        let need = rows * cols * size_of::<B>();
        let fits = self.free.iter_mut().enumerate().rev().map(|(i, plane)| {
            let bytes = plane.allocated_bytes();
            // A plane of the same shape keeps cells that own storage.
            let reshaped = plane.shape() != (rows, cols);
            ((bytes < need, bytes.abs_diff(need), reshaped), i)
        });
        let (_, i) = fits.min_by_key(|(fit, _)| *fit)?;
        Some(self.free.swap_remove(i))
    }

    fn sum(&mut self, x: &FieldMatrix<B>, y: Option<&FieldMatrix<B>>) -> FieldMatrix<B> {
        let (rows, cols) = x.shape();
        let spare = self.take(rows, cols);
        // The assigning path preserves whole-operand policies and can reuse cell storage.
        if let Some(y) = y.filter(|_| !std::mem::needs_drop::<B>() && B::zero_hint().is_some()) {
            assert_eq!(x.shape(), y.shape(), "panel sum: operand shape mismatch");
            let (left, right) = (x.as_data_slice(), y.as_data_slice());
            return if let Some(mut out) = spare {
                let cells = out.scratch_cells(rows, cols);
                cells.clear();
                extend_with_sums(cells, left, right);
                out
            } else {
                let mut data = FieldVec::with_capacity(left.len());
                extend_with_sums(data.backing_mut(), left, right);
                FieldMatrix::from_raw_parts(rows, cols, data)
            };
        }
        let mut out = if let Some(mut out) = spare {
            if out.shape() == x.shape() {
                out.as_data_mut_slice().clone_from_slice(x.as_data_slice());
            } else {
                out.copy_from_matrix(x);
            }
            out
        } else {
            x.clone()
        };
        if let Some(y) = y {
            out += y;
        }
        out
    }

    fn product(
        &mut self,
        choice: Routes,
        x: &FieldMatrix<B>,
        y: &FieldMatrix<B>,
        observe: bool,
        loan: Option<&mut BaseLoan>,
    ) -> FieldMatrix<B> {
        let out = self.take(x.rows(), y.cols());
        multiply_base(
            choice,
            x,
            y,
            out,
            &mut self.transpose,
            observe,
            loan.map(|loan| &mut loan.serial),
        )
    }
}

/// Reusable panel storage for [`panel_gemm`]: the `d` coefficient panels of
/// each operand, the Karatsuba sums and product planes, transposed right operands,
/// evaluated operands, reduced result panels, one output cell, and the packing
/// buffers of the base products, one set for the serial products and one per
/// pair of a concurrent batch. Compact evaluation adds one vector of byte
/// residues and one of `u16` sums, sized to the last product. The
/// evaluation/interpolation map and its byte residues are cached for the
/// workspace's modulus.
///
/// The workspace owns these buffers on whichever thread or pool uses it, and
/// frees them when dropped. A product that panics drops the packing buffers;
/// the next one allocates them again.
#[cfg(not(verify_lean))]
pub struct PanelWorkspace<B: FiniteField> {
    a_panels: Vec<FieldMatrix<B>>,
    b_panels: Vec<FieldMatrix<B>>,
    cell: Vec<B>,
    algorithm: Option<PanelAlgorithm>,
    evaluation: Option<EvaluationPlan<B>>,
    compact: Option<CompactPlan>,
    evaluated_a: Vec<FieldMatrix<B>>,
    evaluated_b: Vec<FieldMatrix<B>>,
    buffers: PanelBuffers<B>,
    coefficients: Vec<FieldMatrix<B>>,
    loan: BaseLoan,
    /// Whether a product first frees the buffers it does not use.
    exact: bool,
    needs: Option<PanelNeeds>,
    route: Option<(PanelAlgorithm, bool, bool)>,
}

/// The inputs that size the buffers of a panel product, beside its route:
/// algorithm, compact residues and concurrent batch.
#[cfg(not(verify_lean))]
#[derive(PartialEq)]
struct PanelNeeds {
    choice: Routes,
    degree: usize,
    shape: (usize, usize, usize),
    workers: usize,
    /// A runtime base selects its kernel by its degree and handle.
    base: (usize, GemmCapability),
    /// The presentation of a runtime base, whose own base field sizes the
    /// buffers that nested products keep in the loan.
    presentation: Option<super::FieldId>,
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> std::fmt::Debug for PanelWorkspace<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PanelWorkspace")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> PanelWorkspace<B> {
    /// An empty workspace; the first [`panel_gemm`] call sizes it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            a_panels: Vec::new(),
            b_panels: Vec::new(),
            cell: Vec::new(),
            algorithm: None,
            evaluation: None,
            compact: None,
            evaluated_a: Vec::new(),
            evaluated_b: Vec::new(),
            buffers: PanelBuffers::default(),
            coefficients: Vec::new(),
            loan: BaseLoan::default(),
            exact: false,
            needs: None,
            route: None,
        }
    }

    /// Frees every buffer if a product with `needs` follows one with others.
    fn keep_for(&mut self, needs: PanelNeeds, loan: Option<&mut BaseLoan>) {
        if self.needs.as_ref().is_some_and(|last| *last != needs) {
            *self = Self {
                algorithm: self.algorithm,
                exact: self.exact,
                ..Self::new()
            };
            if let Some(loan) = loan {
                *loan = BaseLoan::default();
            }
        }
        self.needs = Some(needs);
    }

    /// Frees all but the gathered operands if the route differs from the last.
    fn keep_for_route(&mut self, route: (PanelAlgorithm, bool, bool), loan: Option<&mut BaseLoan>) {
        if self.route.is_some_and(|last| last != route) {
            self.evaluation = None;
            if !route.1 {
                self.compact = None;
            }
            self.evaluated_a = Vec::new();
            self.evaluated_b = Vec::new();
            self.buffers = PanelBuffers::default();
            self.coefficients = Vec::new();
            if let Some(loan) = loan {
                *loan = BaseLoan::default();
            }
        }
        self.route = Some(route);
    }

    /// Lends the base products' parts and the compact buffers to `product` and
    /// takes them back when it returns. A panic drops them.
    pub(super) fn with_loan<R>(
        &mut self,
        product: impl FnOnce(&mut Self, &mut BaseLoan) -> R,
    ) -> R {
        let mut loan = std::mem::take(&mut self.loan);
        let result = product(self, &mut loan);
        self.loan = loan;
        result
    }

    /// Overrides the base-product algorithm of [`panel_gemm`]. `None`
    /// restores its selection rule. A forced evaluation keeps its panels
    /// compact wherever the base field admits byte residues.
    /// Forcing evaluation with too few points panics on the next non-empty product.
    pub fn set_algorithm(&mut self, algorithm: Option<PanelAlgorithm>) {
        self.algorithm = algorithm;
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> Default for PanelWorkspace<B> {
    fn default() -> Self {
        Self::new()
    }
}

// One slot across workspace types, including across prime moduli.
#[cfg(not(verify_lean))]
thread_local! {
    static RETENTION_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // The elimination, panel and field parts of automatic calls. Call-local
    // storage was slower for each role. The largest median ratios of a quiet
    // run on a Ryzen 9 5900X (takt 006255, table in @/issue/7faf5f78) are
    // elimination panels 1.173, Horner panels 1.549 and field part 1.045,
    // sparse RREF 1.429, elimination buffers 1.225, binary elimination 1.128,
    // prime elimination hooks 1.043, word products 1.445, and byte products
    // 1.194 with one copy and 2.824 with three buffers.
    static RETAINED_WORKSPACE: std::cell::RefCell<Option<Box<StoredPart>>> =
        const { std::cell::RefCell::new(None) };
    // The buffers of the thread's last ordinary panel product, empty while one
    // runs. Time of repeated products relative to call-local buffers (quiet
    // run of 28 December 2026, Ryzen 9 5900X, median of seven paired ratios;
    // harness and full table in @/issue/1ee97e73): with four workers 0.54 for
    // GF(7^2) at order 512, 0.93 at 2048, and 0.97 for GF((2^31-1)^2) at 2048;
    // with one worker 0.97 and 0.98 at 2048, and 1.01 to 1.02 for GF(7^2) at
    // orders 128 to 512 and GF(251^3) at 256.
    static KEPT_PANELS: std::cell::Cell<Option<Box<StoredPart>>> =
        const { std::cell::Cell::new(None) };
}

// The thread's base-prime GEMM buffers, outside the retention bound: one set
// per thread, grown to the largest product and never shrunk. Its part holds
// the prime field's scratch type and no other.
#[cfg(not(verify_lean))]
thread_local! {
    // Caller-owned prime packing and output buffers were slower
    // (CORE-11, @/issue/7556f4cf). Quiet runs on a Ryzen 9 5900X, recorded in
    // @/issue/7faf5f78, give the other two roles of a product without a loan.
    // Compact evaluation under a one-byte retention bound took 1.06 to 1.73
    // times as long with vectors of its own (six cells of takt 006303) and
    // 1.11 to 5.26 times with column slabs (twelve cells of 006334). The
    // 1 x 513 x 5 product over a 62-bit prime took 1.05 to 1.06 times as long
    // with its own integer right panel (006255, 006303, 006334).
    static PRIME_GEMM_SCRATCH: std::cell::Cell<Option<WorkspacePart>> =
        const {
            std::cell::Cell::new(Some(WorkspacePart {
                storage: None,
                from_idle: false,
            }))
        };
}

// A Rayon wait can run a sibling on this thread. Expose the replacement
// without keeping a borrow across the wait, and restore even on unwind.
#[cfg(not(verify_lean))]
fn scoped<T: Default, R>(slot: &std::cell::Cell<T>, value: T, run: impl FnOnce(&mut T) -> R) -> R {
    struct Restore<'a, T: Default>(&'a std::cell::Cell<T>, T);
    impl<T: Default> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(std::mem::take(&mut self.1));
        }
    }
    let mut previous = Restore(slot, slot.replace(value));
    run(&mut previous.1)
}

/// Releases the calling thread's idle elimination, panel, field, prime GEMM,
/// prime matvec and wide split-product buffers. A call with no idle workspace
/// does nothing.
///
/// By default a thread keeps the coefficient planes and packing buffers that
/// its last ordinary panel product used, one whose caller passes no
/// [`PanelWorkspace`], without a limit. A repeated product of the same shape,
/// base field, relative degree, route and pool width then allocates only its
/// result. Another product first frees the buffers it does not use. A square
/// quadratic product leaves about four times the bytes of its result
/// resident, plus the packing buffers of its base products. They stay
/// until this function runs on that thread, another ordinary panel product
/// replaces them, or the thread ends. In a pool, the worker that called the
/// product holds them, so `rayon::broadcast(|_| release_thread_scratch())`
/// frees them for the whole pool. A panic frees the buffers of the unwound
/// product. The rest of this section describes the other buffers, and under an
/// explicit
/// [`gemm.panel_workspace_retention_bytes`](crate::tuning::GemmSelectors::with_panel_workspace_retention_bytes)
/// also those of ordinary panel products.
///
/// A cold call or a growing shape allocates its live scratch on demand. Each
/// automatic call checks out its elimination and panel buffers by type. If all
/// buffers of the requested type are in use, the call starts cold. The parts
/// those buffers lend to nested products, and every buffer of a caller's
/// [`PanelWorkspace`], stay with their owner. On return, the thread keeps its
/// elimination, panel and field parts in that order while they fit the
/// per-thread bound `B`. Older idle parts are evicted as needed to keep the
/// total at or below `B`. The charge includes spare capacity, matrix
/// descriptors, the evaluation plan and storage for the parts themselves. A
/// panel part includes the charge for the panel and field parts it lends to
/// its base products, serial and concurrent, so an elimination keeps its
/// nested panel products' buffers and its base fields' GEMM buffers inside its
/// own parts. Repeated compatible calls reuse the large temporaries of every
/// kept part. Elimination drops heap-owning cells before keeping their backing
/// arrays. Returned outputs belong to the caller. The field's [packed
/// powers](crate::field::resources::ResourcePolicy) live outside `B` and
/// remain available after scratch release.
///
/// With last-level cache size `C`, a thread in a Rayon pool of width `W`
/// defaults to `B = floor(C / W)`, for at most `C` idle bytes in these parts
/// across the pool. An external thread defaults to `B = floor(C / W_g)` for the global
/// pool width `W_g`, so `T` external threads retain up to `T * C / W_g`.
/// Without the `parallel` feature, `H` physical cores sharing the cache give
/// `C / H` per thread.
/// An unknown cache budget uses the detected L2 size or its conservative
/// 256 KiB fallback. Independent pools add their own bounds.
/// [`gemm.panel_workspace_retention_bytes`](crate::tuning::GemmSelectors::with_panel_workspace_retention_bytes)
/// overrides the per-thread bound and applies it to ordinary panel products
/// too. Zero disables retention of these parts: an ordinary panel product
/// frees its planes and packing buffers on every thread before it returns.
/// It does so under any bound when its field or base field carries
/// [`ResourcePolicy::Prohibit`]. An operation that runs several panel products
/// under this policy, such as an elimination or the evaluation of a polynomial
/// at a matrix, frees their planes and packing buffers before it returns.
///
/// Small-prime matvec buffers and the wide Karatsuba buffer each have a
/// separate allowance. Their first use resolves tuning. The default uses the
/// current pool share or the per-core share outside a pool, without starting
/// a global pool. A change of pool width takes effect on reuse. Packing a
/// word-prime matrix resolves its
/// [stack budget](crate::tuning::GemmSelectors::with_word_matvec_stack_bytes).
/// The pack owns the planes and residues of products above that budget
/// under the same per-buffer allowance. They survive a thread release and
/// are freed when the pack drops.
///
/// The pack and output buffers of base-prime products that run on no lent part
/// are one set per thread, which includes the integer right panel and the
/// vectors of compact evaluation. These are lone products, medium-prime
/// matrix-vector products and, under a positive explicit bound, the base
/// products and compact evaluation of ordinary panel products. Each set retains its peak capacity outside `B` to
/// avoid repeatedly faulting in fresh pages for nested products
/// (@/issue/4681d2c3). At a bound of zero, an elimination or panel product
/// releases an idle set before it runs. After release, the next use allocates
/// and fills the buffers again. A product that runs while the thread's set is
/// in use allocates its own buffers. Inside an elimination, a [`panel_gemm`]
/// call or an ordinary panel product without an explicit positive bound, every
/// base product runs on the parts its workspace lends, on whichever worker
/// runs it. Elsewhere, a small-prime batch that splits its rows across the
/// pool uses the submitter's byte buffers for all pairs. These grow to hold
/// the combined left operands, right operands and outputs, one byte per entry.
///
/// # Complexity
///
/// Drops the retained buffers in time proportional to the number of allocations.
///
/// # Panics
///
/// This function does not panic.
#[cfg(not(verify_lean))]
pub fn release_thread_scratch() {
    release_idle(&RETAINED_WORKSPACE);
    let _ = KEPT_PANELS.try_with(std::cell::Cell::take);
    // A running product holds the part, so its slot is empty and stays so.
    let _ = PRIME_GEMM_SCRATCH.try_with(|slot| {
        if slot.take().is_some() {
            slot.set(Some(WorkspacePart::default()));
        }
    });
    #[cfg(feature = "simd")]
    crate::gfp::simd_ops::release_matvec_scratch();
    crate::gf2m::wide::release_split_scratch();
}

#[cfg(not(verify_lean))]
pub(crate) fn release_idle<T: Default>(key: &'static std::thread::LocalKey<std::cell::RefCell<T>>) {
    let _ = key.try_with(|slot| {
        if let Ok(mut idle) = slot.try_borrow_mut() {
            *idle = T::default();
        }
    });
}

/// A thread may join a Rayon pool after using its buffers outside one.
/// The tuning profile is immutable, but its cache share depends on the pool.
pub(crate) struct ThreadBuffers<B> {
    buffers: B,
    limit: Option<(Option<usize>, usize)>,
}

/// Buffers lent together, each held to the same limit.
pub(crate) trait BufferSet {
    fn empty() -> Self;
    fn exceeds(&self, bound: usize) -> bool;
    /// Frees every buffer above `bound` bytes.
    fn trim(&mut self, bound: usize);
}

impl<T, const N: usize> BufferSet for [Vec<T>; N] {
    fn empty() -> Self {
        [const { Vec::new() }; N]
    }

    #[inline]
    fn exceeds(&self, bound: usize) -> bool {
        self.iter()
            .any(|buffer| buffer.capacity() * size_of::<T>() > bound)
    }

    #[cold]
    fn trim(&mut self, bound: usize) {
        for buffer in self {
            if buffer.capacity() * size_of::<T>() > bound {
                *buffer = Vec::new();
            }
        }
    }
}

impl<A: BufferSet, B: BufferSet> BufferSet for (A, B) {
    fn empty() -> Self {
        (A::empty(), B::empty())
    }

    #[inline]
    fn exceeds(&self, bound: usize) -> bool {
        self.0.exceeds(bound) || self.1.exceeds(bound)
    }

    #[cold]
    fn trim(&mut self, bound: usize) {
        self.0.trim(bound);
        self.1.trim(bound);
    }
}

impl<B: BufferSet> Default for ThreadBuffers<B> {
    fn default() -> Self {
        Self::new(B::empty())
    }
}

impl<B> ThreadBuffers<B> {
    pub(crate) const fn new(buffers: B) -> Self {
        Self {
            buffers,
            limit: None,
        }
    }
}

#[cfg(feature = "test-support")]
impl<T, const N: usize> ThreadBuffers<[Vec<T>; N]> {
    pub(crate) fn bytes(&self) -> [usize; N] {
        self.buffers
            .each_ref()
            .map(|v| v.capacity() * size_of::<T>())
    }
}

impl<B: BufferSet> ThreadBuffers<B> {
    /// Whether no buffer holds an allocation.
    #[cfg(feature = "simd")]
    pub(crate) fn is_unallocated(&self) -> bool {
        !self.buffers.exceeds(0)
    }

    #[cfg(all(test, feature = "simd"))]
    pub(crate) fn buffers(&self) -> &B {
        &self.buffers
    }

    #[inline]
    fn run<R>(
        &mut self,
        pool_width: Option<usize>,
        resolve: impl FnOnce() -> usize,
        run: impl FnOnce(&mut B) -> R,
    ) -> R {
        // Enforce the limit on unwind as well as a normal return.
        struct Loan<'a, B: BufferSet> {
            buffers: &'a mut B,
            bound: usize,
        }
        impl<B: BufferSet> Drop for Loan<'_, B> {
            fn drop(&mut self) {
                if self.buffers.exceeds(self.bound) {
                    self.buffers.trim(self.bound);
                }
            }
        }

        let bound = match self.limit {
            Some((width, bound)) if width == pool_width => bound,
            _ => {
                let bound = resolve();
                self.limit = Some((pool_width, bound));
                bound
            }
        };
        let loan = Loan {
            buffers: &mut self.buffers,
            bound,
        };
        run(loan.buffers)
    }
}

/// A reentrant product runs with its own buffers.
#[inline]
pub(crate) fn with_thread_buffers<B: BufferSet + 'static, R>(
    key: &'static std::thread::LocalKey<std::cell::RefCell<ThreadBuffers<B>>>,
    run: impl FnOnce(&mut B) -> R,
) -> R {
    key.with(|slot| lend_buffers(slot.try_borrow_mut().ok().as_deref_mut(), run))
}

/// Lends `held` under the scratch buffer limit, or buffers of the call's own
/// where the owner's are in use.
#[inline]
pub(crate) fn lend_buffers<B: BufferSet, R>(
    held: Option<&mut ThreadBuffers<B>>,
    run: impl FnOnce(&mut B) -> R,
) -> R {
    // One call of `run`, so that its body is compiled in place.
    let mut fresh;
    let slot = match held {
        Some(slot) => slot,
        None => {
            fresh = ThreadBuffers::default();
            &mut fresh
        }
    };
    #[cfg(feature = "parallel")]
    let width = rayon::current_thread_index().map(|_| rayon::current_num_threads());
    #[cfg(not(feature = "parallel"))]
    let width = None;
    slot.run(
        width,
        || crate::tuning::active().gemm().scratch_buffer_limit(),
        run,
    )
}

/// Sums the allocated bytes in the calling thread's idle workspace parts and
/// the buffers of its last ordinary panel product, in time proportional to
/// the number of parts.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
#[must_use]
pub fn retained_thread_scratch_bytes() -> usize {
    let panels = KEPT_PANELS.take();
    let panel_bytes = panels.as_ref().map_or(0, |part| part.bytes);
    KEPT_PANELS.set(panels);
    let idle_bytes: usize = RETAINED_WORKSPACE.with(|slot| {
        let idle = slot.borrow();
        std::iter::successors(idle.as_deref(), |part| part.next.as_deref())
            .map(|part| part.bytes)
            .sum()
    });
    panel_bytes + idle_bytes
}

/// Inspects an idle part without a checkout, reordering or eviction.
#[cfg(all(not(verify_lean), test, feature = "parallel"))]
pub(crate) fn inspect_idle<W: RetainedWorkspace, T>(inspect: impl FnOnce(&W) -> T) -> Option<T> {
    RETAINED_WORKSPACE.with(|slot| {
        let idle = slot.borrow();
        std::iter::successors(idle.as_deref(), |part| part.next.as_deref())
            .find_map(|part| (&part.workspace as &dyn std::any::Any).downcast_ref::<W>())
            .map(inspect)
    })
}

#[cfg(not(verify_lean))]
pub(crate) trait RetainedWorkspace: std::any::Any + Send + Sync {
    /// Releases heap-owning cells and returns the capacity of the remaining buffers.
    fn idle_buffer_bytes(&mut self) -> usize;
}

// The link travels with its workspace, so checkout and return never allocate
// bookkeeping on a warm call. The idle list is most-recently-used first.
#[cfg(not(verify_lean))]
struct StoredPart<W: ?Sized = dyn RetainedWorkspace> {
    next: Option<Box<StoredPart>>,
    bytes: usize,
    workspace: W,
}

#[cfg(not(verify_lean))]
impl StoredPart {
    fn take(mut idle: &mut Option<Box<Self>>, id: std::any::TypeId) -> Option<Box<Self>> {
        loop {
            if let Some(mut part) = idle.take_if(|part| part.workspace.type_id() == id) {
                *idle = part.next.take();
                return Some(part);
            }
            idle = &mut idle.as_mut()?.next;
        }
    }
}

#[cfg(all(test, not(verify_lean)))]
std::thread_local! {
    static CHECKOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The workspace parts `f` checks out on the calling thread, warm or cold.
#[cfg(all(test, not(verify_lean)))]
pub(super) fn count_checkouts<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = CHECKOUTS.get();
    let result = f();
    (result, CHECKOUTS.get() - before)
}

// A public type in a private module: carrier hooks receive it, and no path
// outside the crate names it.
mod lent {
    /// Typed storage lent to panel products and field hooks. The default part
    /// allocates its storage and belongs to its holder.
    #[derive(Default)]
    pub struct WorkspacePart {
        #[cfg(not(verify_lean))]
        pub(super) storage: Option<Box<super::StoredPart>>,
        /// Whether an empty part first looks in the thread's idle list, and
        /// the storage of a panel part returns to it.
        #[cfg(not(verify_lean))]
        pub(super) from_idle: bool,
    }

    impl std::fmt::Debug for WorkspacePart {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WorkspacePart").finish_non_exhaustive()
        }
    }

    /// The parts a product lends to its own panel route and to its field hooks.
    #[cfg(not(verify_lean))]
    #[derive(Default, Debug)]
    pub struct ProductParts {
        pub(super) panels: WorkspacePart,
        pub(super) fields: WorkspacePart,
    }
}
#[cfg(not(verify_lean))]
pub(crate) use lent::ProductParts;
pub(crate) use lent::WorkspacePart;

#[cfg(all(feature = "parallel", feature = "simd", not(verify_lean)))]
impl ProductParts {
    /// The part this product lends to its field hooks.
    pub(crate) fn fields(&mut self) -> &mut WorkspacePart {
        &mut self.fields
    }
}

impl WorkspacePart {
    /// A part of an automatic call, which starts from the thread's idle storage.
    pub(crate) fn automatic() -> Self {
        Self {
            #[cfg(not(verify_lean))]
            storage: None,
            #[cfg(not(verify_lean))]
            from_idle: true,
        }
    }
}

#[cfg(not(verify_lean))]
impl WorkspacePart {
    /// Whether the part holds a `W`.
    #[inline]
    pub(crate) fn holds<W: RetainedWorkspace>(&self) -> bool {
        self.storage.as_deref().is_some_and(StoredPart::holds::<W>)
    }

    #[inline]
    pub(crate) fn get<W: RetainedWorkspace + Default>(&mut self) -> &mut W {
        // The element type a part serves fixes its scratch type.
        let from_idle = self.from_idle;
        let part = self.storage.get_or_insert_with(|| {
            #[cfg(test)]
            CHECKOUTS.set(CHECKOUTS.get() + 1);
            from_idle
                .then(|| {
                    RETAINED_WORKSPACE.with(|slot| {
                        if RETENTION_DISABLED.get() {
                            return None;
                        }
                        slot.try_borrow_mut().ok().and_then(|mut idle| {
                            StoredPart::take(&mut idle, std::any::TypeId::of::<W>())
                        })
                    })
                })
                .flatten()
                .unwrap_or_else(|| {
                    Box::new(StoredPart {
                        workspace: W::default(),
                        bytes: 0,
                        next: None,
                    })
                })
        });
        (&mut part.workspace as &mut dyn std::any::Any)
            .downcast_mut()
            .expect("workspace part has the checkout's field type")
    }

    fn idle_bytes(&mut self) -> usize {
        self.storage.as_deref_mut().map_or(0, StoredPart::charge)
    }
}

#[cfg(not(verify_lean))]
impl StoredPart {
    fn holds<W: RetainedWorkspace>(&self) -> bool {
        self.workspace.type_id() == std::any::TypeId::of::<W>()
    }

    fn charge(&mut self) -> usize {
        std::mem::size_of_val(self) + self.workspace.idle_buffer_bytes()
    }
}

#[cfg(not(verify_lean))]
pub(crate) struct ThreadWorkspace {
    elimination: WorkspacePart,
    base: ProductParts,
}

#[cfg(not(verify_lean))]
impl Default for ThreadWorkspace {
    fn default() -> Self {
        Self {
            elimination: WorkspacePart::automatic(),
            base: ProductParts {
                panels: WorkspacePart::automatic(),
                fields: WorkspacePart::automatic(),
            },
        }
    }
}

#[cfg(not(verify_lean))]
impl ThreadWorkspace {
    /// An elimination scratch `W` and the part lent to the field's hooks.
    pub(super) fn elimination_scratch<W: RetainedWorkspace + Default>(
        &mut self,
    ) -> (&mut W, &mut WorkspacePart) {
        (self.elimination.get(), &mut self.base.fields)
    }

    pub(super) fn panels(&mut self) -> &mut WorkspacePart {
        &mut self.base.panels
    }

    /// The elimination workspace, then the parts lent to panel products and
    /// to the field's Schur and triangular-leaf hooks.
    pub(super) fn elimination<F: FiniteField>(
        &mut self,
    ) -> (
        &mut super::ple::EliminationWorkspace<F>,
        &mut WorkspacePart,
        &mut WorkspacePart,
    ) {
        (
            self.elimination.get(),
            &mut self.base.panels,
            &mut self.base.fields,
        )
    }

    /// Returns parts checked out after the fact, as `with_retained_workspace`
    /// does around its closure. A bound of zero drops them and the idle list.
    fn retain_within(self, bound: usize) {
        let _ = RETAINED_WORKSPACE.try_with(|slot| {
            if RETENTION_DISABLED.get() {
                return;
            }
            let Ok(mut idle) = slot.try_borrow_mut() else {
                return;
            };
            if bound == 0 {
                idle.take();
            } else {
                self.retain(&mut idle, bound);
            }
        });
    }

    fn retain(self, idle: &mut Option<Box<StoredPart>>, bound: usize) {
        let panels = self.base.panels;
        let parts = [
            self.elimination.storage,
            // A prohibited product made this part local to the operation.
            panels.storage.filter(|_| panels.from_idle),
        ];
        // Most eliminations lend no field part; they keep the two-part walk.
        match self.base.fields.storage {
            None => retain_parts(parts, idle, bound),
            fields => {
                let [elimination, panels] = parts;
                retain_parts([elimination, panels, fields], idle, bound)
            }
        }
    }
}

/// Charges `parts` in order against `bound` and returns those that fit to the
/// front of the idle list, evicting older idle parts beyond the bound.
#[cfg(not(verify_lean))]
fn retain_parts<const N: usize>(
    mut parts: [Option<Box<StoredPart>>; N],
    idle: &mut Option<Box<StoredPart>>,
    bound: usize,
) {
    let mut remaining = bound;
    for slot in &mut parts {
        let Some(part) = slot else { continue };
        part.bytes = part.charge();
        match remaining.checked_sub(part.bytes) {
            Some(left) => remaining = left,
            None => *slot = None,
        }
    }
    for part in parts.iter().flatten() {
        // Same-type re-entry can return a second workspace first.
        StoredPart::take(idle, part.workspace.type_id());
    }
    let mut older = &mut *idle;
    while older.as_ref().is_some_and(|part| part.bytes <= remaining) {
        let part = older.as_mut().unwrap();
        remaining -= part.bytes;
        older = &mut part.next;
    }
    *older = None;
    for mut part in parts.into_iter().flatten() {
        part.next = idle.take();
        *idle = Some(part);
    }
}

#[cfg(not(verify_lean))]
pub(crate) fn with_retained_workspace<R>(
    bound: usize,
    use_workspace: impl FnOnce(&mut ThreadWorkspace) -> R,
) -> R {
    RETAINED_WORKSPACE.with(|slot| {
        let mut workspace = ThreadWorkspace::default();
        if RETENTION_DISABLED.get() || slot.try_borrow_mut().is_err() {
            return use_workspace(&mut workspace);
        }
        if bound == 0 {
            release_thread_scratch();
            return RETENTION_DISABLED
                .with(|flag| scoped(flag, true, |_| use_workspace(&mut workspace)));
        }
        let result = use_workspace(&mut workspace);
        workspace.retain(&mut slot.borrow_mut(), bound);
        result
    })
}

#[cfg(test)]
pub(crate) fn with_retained_panels<W: RetainedWorkspace + Default, R>(
    bound: usize,
    product: impl FnOnce(&mut W) -> R,
) -> R {
    with_retained_workspace(bound, |w| product(w.base.panels.get()))
}

/// Lend both kernel scratch parts for a sequence of products, returning
/// any checked-out storage under the thread's ordinary retention bound.
pub(super) fn with_product_parts<R>(
    product: impl FnOnce(&mut WorkspacePart, &mut WorkspacePart) -> R,
) -> R {
    #[cfg(not(verify_lean))]
    return with_retained_workspace(
        crate::tuning::active().gemm().panel_workspace_limit(),
        |w| product(&mut w.base.panels, &mut w.base.fields),
    );
    #[cfg(verify_lean)]
    product(&mut WorkspacePart::default(), &mut WorkspacePart::default())
}

/// Runs `product` with a field part that is checked out and retained only if
/// a hook materializes it; a declining hook costs no thread-local access, no
/// retention bound and no walk over the idle list. Out of line, so the
/// workspace's drop and retention code stays out of the callers' hot loops.
#[inline(never)]
pub(crate) fn with_gemm_field<R>(product: impl FnOnce(&mut WorkspacePart) -> R) -> R {
    #[cfg(not(verify_lean))]
    return {
        let mut workspace = ThreadWorkspace::default();
        let result = product(&mut workspace.base.fields);
        if workspace.base.fields.storage.is_some() {
            workspace.retain_within(crate::tuning::active().gemm().panel_workspace_limit());
        }
        result
    };
    #[cfg(verify_lean)]
    product(&mut WorkspacePart::default())
}

/// Runs `f` on the calling thread's base-prime GEMM scratch part, which holds
/// a `W`, for as long as `f` runs. If the slot is empty or the thread is
/// being destroyed, `f` receives `None` and allocates its own buffers.
/// A batch leaves a fresh part for tasks the caller runs while waiting.
#[cfg(not(verify_lean))]
pub(crate) fn with_prime_gemm_part<W: RetainedWorkspace + Default, R>(
    replacement: Option<WorkspacePart>,
    f: impl FnOnce(Option<&mut WorkspacePart>) -> R,
) -> R {
    #[cfg(any(test, feature = "test-support"))]
    UNLENT_PRIME_GEMM_CALLS.set(UNLENT_PRIME_GEMM_CALLS.get() + 1);
    let mut f = Some(f);
    let ran = PRIME_GEMM_SCRATCH.try_with(|slot| {
        scoped(slot, replacement, |part| {
            let part = part.as_mut()?;
            part.storage.get_or_insert_with(|| {
                Box::new(StoredPart {
                    workspace: W::default(),
                    bytes: 0,
                    next: None,
                })
            });
            Some(f.take()?(Some(part)))
        })
    });
    match ran {
        Ok(Some(result)) => result,
        _ => f.take().expect("the closure ran at most once")(None),
    }
}

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
thread_local! {
    static UNLENT_PRIME_GEMM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The prime products and matrix-vector products the calling thread has run
/// without a lent part, on its prime GEMM scratch or on fresh buffers. The
/// count only grows.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
#[must_use]
pub fn unlent_prime_gemm_calls() -> usize {
    UNLENT_PRIME_GEMM_CALLS.get()
}

/// Runs `check` while the calling thread's prime GEMM scratch is borrowed, so
/// a product inside it allocates its own buffers.
///
/// # Panics
///
/// Panics if the scratch is already borrowed.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
pub fn with_prime_gemm_scratch_borrowed<R>(check: impl FnOnce() -> R) -> R {
    PRIME_GEMM_SCRATCH.with(|slot| {
        scoped(slot, None, |part| {
            assert!(part.is_some(), "prime scratch already borrowed");
            check()
        })
    })
}

/// Bytes the calling thread's prime GEMM scratch holds, in time constant in
/// the number of buffers.
///
/// # Panics
///
/// Panics if the scratch is borrowed.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
#[must_use]
pub fn prime_gemm_scratch_bytes() -> usize {
    PRIME_GEMM_SCRATCH.with(|slot| {
        scoped(slot, None, |part| {
            part.as_mut()
                .expect("prime scratch already borrowed")
                .storage
                .as_deref_mut()
                .map_or(0, |s| s.workspace.idle_buffer_bytes())
        })
    })
}

/// `product` on the caller's lent part, or on the buffers `F` draws for a call
/// that lends none ([`FiniteField::with_gemm_scratch`]).
pub(crate) fn with_lent_fields<F: FiniteField, R>(
    lent: Option<&mut WorkspacePart>,
    product: impl FnOnce(Option<&mut WorkspacePart>) -> R,
) -> R {
    match lent {
        Some(part) => product(Some(part)),
        None => F::with_gemm_scratch(product),
    }
}

/// Runs `product` with the immediate base's panel buffers under the thread's
/// retention bound. Its base products draw their field scratch at the leaf.
#[cfg(not(verify_lean))]
pub(crate) fn with_panel_parts<B: FiniteField, R>(
    product: impl FnOnce(&mut PanelWorkspace<B>) -> R,
) -> R {
    let bound = crate::tuning::active().gemm().panel_workspace_limit();
    with_retained_workspace(bound, |thread| {
        let workspace = thread.panels().get::<PanelWorkspace<B>>();
        workspace.set_algorithm(None);
        product(workspace)
    })
}

/// Runs an ordinary panel product, one whose caller lends no workspace, on
/// the buffers of the thread's last one, and keeps those this one used. The
/// buffers leave the thread for the call: a product nested in it starts
/// cold, and a panic frees them. An explicit retention bound uses the idle
/// list and the thread's prime scratch. A bound of zero, or
/// [`ResourcePolicy::Prohibit`] as the `policy` of the resolved operands,
/// frees the last product's buffers first and every buffer on return. Under
/// a positive bound, a prohibited product leaves the idle list as it is.
#[cfg(not(verify_lean))]
pub(super) fn with_ordinary_panels<B: FiniteField, R>(
    policy: ResourcePolicy,
    product: impl FnOnce(&mut PanelWorkspace<B>, Option<&mut BaseLoan>) -> R,
) -> R {
    let bound = crate::tuning::active()
        .gemm()
        .panel_workspace_retention_bytes();
    let prohibited = policy == ResourcePolicy::Prohibit;
    if !prohibited && bound.is_some_and(|bound| bound > 0) {
        return with_panel_parts(|workspace| product(workspace, None));
    }
    let product = |workspace: &mut PanelWorkspace<B>| {
        workspace.with_loan(|workspace, loan| product(workspace, Some(loan)))
    };
    if bound == Some(0) {
        return with_retained_workspace(0, |_| product(&mut PanelWorkspace::new()));
    }
    if RETENTION_DISABLED.get() {
        return product(&mut PanelWorkspace::new());
    }
    if prohibited {
        let _ = KEPT_PANELS.try_with(std::cell::Cell::take);
        return RETENTION_DISABLED
            .with(|flag| scoped(flag, true, |_| product(&mut PanelWorkspace::new())));
    }
    let kept = KEPT_PANELS.try_with(std::cell::Cell::take).ok().flatten();
    let mut part = WorkspacePart {
        // A workspace over another base is freed here.
        storage: kept.filter(|kept| kept.holds::<PanelWorkspace<B>>()),
        from_idle: false,
    };
    let workspace = part.get::<PanelWorkspace<B>>();
    workspace.exact = true;
    workspace.set_algorithm(None);
    let result = product(workspace);
    if let Some(mut kept) = part.storage {
        kept.bytes = kept.charge();
        let _ = KEPT_PANELS.try_with(|slot| slot.set(Some(kept)));
    }
    result
}

/// The parts a panel workspace lends to its base products: one set for the
/// serial products, which run one at a time, and one set per pair of the
/// widest concurrent batch, which each pool task takes to its worker.
#[cfg(not(verify_lean))]
#[derive(Default)]
pub(crate) struct BaseLoan {
    serial: ProductParts,
    concurrent: Vec<ProductParts>,
    /// Residue bytes and sum lanes of the last product, if it ran compact.
    compact: (Vec<u8>, Vec<u16>),
}

#[cfg(not(verify_lean))]
impl BaseLoan {
    /// The parts of a batch of `pairs` products, the `i`th for pair `i`.
    fn batch(&mut self, pairs: usize) -> &mut [ProductParts] {
        if self.concurrent.len() < pairs {
            self.concurrent.resize_with(pairs, ProductParts::default);
        }
        &mut self.concurrent[..pairs]
    }

    fn idle_bytes(&mut self) -> usize {
        let own = self.concurrent.capacity() * size_of::<ProductParts>()
            + self.compact.0.capacity()
            + self.compact.1.capacity() * size_of::<u16>();
        std::iter::once(&mut self.serial)
            .chain(&mut self.concurrent)
            .map(|parts| parts.panels.idle_bytes() + parts.fields.idle_bytes())
            .sum::<usize>()
            + own
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> RetainedWorkspace for PanelWorkspace<B> {
    fn idle_buffer_bytes(&mut self) -> usize {
        // A runtime base can own its modulus and heap-backed coefficients.
        if std::mem::needs_drop::<B>() {
            self.evaluation = None;
            self.cell.clear();
        }
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }

        let mut total = bytes(&self.cell) + self.loan.idle_bytes();
        for planes in [
            &mut self.a_panels,
            &mut self.b_panels,
            &mut self.evaluated_a,
            &mut self.evaluated_b,
            &mut self.coefficients,
            &mut self.buffers.free,
        ] {
            total += bytes(planes);
            total += planes
                .iter_mut()
                .map(FieldMatrix::idle_bytes)
                .sum::<usize>();
        }
        total += bytes(&self.buffers.batch_transposes);
        let serial = self.buffers.transpose.iter_mut();
        for transpose in serial.chain(self.buffers.batch_transposes.iter_mut().flatten()) {
            total += transpose.idle_bytes();
        }
        if let Some(plan) = &mut self.evaluation {
            total += bytes(&plan.modulus)
                + bytes(&plan.evaluation)
                + plan.evaluation.iter().map(bytes).sum::<usize>()
                + plan.recombination.allocated_bytes();
        }
        if let Some(plan) = &self.compact {
            total += bytes(&plan.modulus)
                + bytes(&plan.evaluation)
                + plan.evaluation.iter().map(bytes).sum::<usize>()
                + bytes(&plan.recombination);
        }
        total
    }
}

/// `out ← alpha · a · b + beta · out` through coefficient panels, for any
/// shape. The default selects evaluation/interpolation when `d >= 3`,
/// `p >= 2d - 2` and the immediate base's whole-product capability reports at
/// most four lanes (including scalar lane width 1), because its evaluation
/// and interpolation passes over full base elements cost $O(d(2d-1))$ panel
/// operations per product, which a packed-lane base product does not repay.
///
/// Evaluation runs compact when the immediate base is a prime field whose
/// product at this shape is a byte-lane row-panel kernel, `p >= 2d - 2`, and
/// $(2d-1)(p-1)^2$ fits a `u16` lane: both operands' panels are encoded once
/// as byte residues, the right one transposed, each point evaluates in `u16`
/// lanes with one reduction, the base kernel multiplies each pair of
/// evaluations, and the products accumulate, weighted by interpolation
/// composed with the fold, in `u16` sums reduced once per coefficient.
/// Without the lane condition above, the default selects compact evaluation
/// when the base products it saves cover its transforms, both counted in
/// vectors of the base kernel's register of $L$ byte lanes:
/// $(K(d) - (2d-1))\,mn\lceil k/L \rceil \ge \lceil (w_e(mk + kn) + w_r mn)
/// / \lceil L/2 \rceil \rceil$, where $w_e$ counts the nonzero weights of the
/// points other than zero and infinity plus one reduction for each, and
/// $w_r$ the nonzero weights of interpolation composed with the fold by the
/// modulus. Otherwise it uses [`base_product_count`]`(d)` Karatsuba products.
/// [`PanelWorkspace::set_algorithm`] overrides the algorithm.
///
/// `a`, `b` and `out` are views of any row stride. An empty inner dimension
/// gives `out ← beta · out`, and an empty output is left untouched.
///
/// Each output cell is `alpha · p + beta · c` in the carrier's arithmetic,
/// as on the generic route, so the runtime-field checks of that arithmetic
/// apply to `alpha`, `beta` and `out` whatever their values. For
/// `(alpha, beta) = (1, 0)`, scatter writes the folded coefficients directly.
///
/// # Panics
///
/// Panics if `a.cols() != b.rows()` or `out` is not `a.rows() × b.cols()`,
/// when evaluation is forced with insufficient prime-subfield points,
/// and wherever the carrier's own arithmetic panics for these operands.
///
/// Panics if operands it reads belong to different runtime fields, leaving the
/// destination's contents unspecified.
///
/// # Complexity
///
/// $2d - 1$ or $K(d)$ base-field products of shape `m × k` by `k × n`, plus
/// $O(K(d)(mk + kn) + d^2 mn)$ base-field operations for the panel gather,
/// the Karatsuba operand sums and recombination at every recursion level,
/// the fold and the scatter. Evaluation uses $O(d^2(mk + kn + mn))$
/// base operations. Its $d \times (2d - 1)$ interpolation/fold matrix is
/// cached in the workspace for its modulus, with its byte residues;
/// constructing it takes $O(d^3)$ base
/// operations. Compact evaluation holds $d(mk + kn)$ operand residues,
/// $(2d-3)kn$ right evaluations and $mk + mn$ work bytes, plus $d\,mn$ `u16`
/// output sums and one `u16` evaluation chunk per interior point and row block
/// in the workspace's packing buffers. For a base field with a concurrent
/// batch kernel, evaluation and degree-two Karatsuba use the caller's Rayon pool
/// when the smaller of its worker count and the independent product count reaches
/// two by default.
/// With the default minimum, degree-two Karatsuba over
/// Mersenne-31 runs successive products across the full pool if the row
/// chunks fill it and an uneven batch would give each product fewer than
/// two workers. The row grain derived from the shape and caches determines
/// how many chunks can occupy the pool.
/// Point evaluation and coefficient folding also use the pool when the larger
/// base operand panel reaches the private L2 capacity, or the override in
/// [`crate::reference::PanelSchedule`].
/// Compact evaluation uses the pool under that operand condition only: it
/// encodes each panel and evaluates the right operand at each point as
/// separate tasks, then splits the output rows into blocks across the workers,
/// each running every point on its rows.
/// Other Karatsuba products batch each terminal group of three or six
/// independently. A base product needs one vector chunk per base element
/// in private L2 by default. [`crate::reference::PanelSchedule`] sets the
/// recursive grain. [`crate::reference::Routes::with_panel_batch_cap`] bounds
/// the number of operand pairs staged per wave for a single call.
/// A batch of small-prime byte-lane products splits its rows if the
/// products leave a partial wave on the available workers and the combined
/// output has more full chunks than products. Each chunk has
/// `ceil(L2 bytes / (k·n))` rows. The batch packs all pairs concurrently
/// and sweeps the rows in at most `min(workers, chunks)` tasks. Otherwise
/// each product runs as one task. See [`crate::reference::BytePrimeBatch`].
/// One worker streams the products sequentially.
///
/// For `r = 2d - 1` evaluation points the concurrent batch holds at most
/// `r - 1` extra operand pairs and results relative to streaming, or
/// `(r - 1)(mk + kn + mn)` base elements. Quadratic Karatsuba shares the
/// gathered operands and holds the same sum pair and three results as the
/// sequential path. Recursive Karatsuba stages operand pairs for one terminal
/// group, subject to the batch cap. At most `min(workers, w)` products of a
/// batch of `w` run at once (`w = r`, `3` for quadratic Karatsuba, or the
/// staged pairs), while the workspace keeps storage for all `w` in any pool:
/// one set of base-kernel buffers, which holds the right operand in the
/// layout of the selected kernel, and one transposed right operand per
/// product, beside the sums and results. A small-prime batch that splits its
/// rows places a result without workspace storage in a Karatsuba sum with at
/// least as many entries. The submitter consumes results in pair order.
#[cfg(not(verify_lean))]
pub fn panel_gemm<F: PanelCarrier, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    workspace: &mut PanelWorkspace<F::Base>,
) {
    panel_gemm_with_workspace(Routes::AUTOMATIC, alpha, a, b, beta, out, workspace);
}

/// Multiply under these routes using the supplied workspace with the
/// same result, cost and panics as [`panel_gemm`].
#[cfg(not(verify_lean))]
pub(crate) fn panel_gemm_with_workspace<
    F: PanelCarrier,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
>(
    routes: Routes,
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    workspace: &mut PanelWorkspace<F::Base>,
) {
    workspace.with_loan(|workspace, loan| {
        panel_gemm_with_observations(
            routes,
            (alpha, beta),
            (a, b),
            out,
            (workspace, Some(loan)),
            true,
            false,
        );
    });
}

#[cfg(not(verify_lean))]
fn panel_gemm_with_observations<
    F: PanelCarrier,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
>(
    choice: Routes,
    (alpha, beta): (&F, &F),
    (a, b): (&A, &B),
    out: &mut MatViewMut<'_, F>,
    (workspace, loan): (&mut PanelWorkspace<F::Base>, Option<&mut BaseLoan>),
    record_observations: bool,
    owned: bool,
) {
    let (m, k) = (a.rows(), a.cols());
    let n = b.cols();
    assert_eq!(
        k,
        b.rows(),
        "panel_gemm: inner dimensions must match ({} vs {})",
        k,
        b.rows()
    );
    assert_eq!(
        (m, n),
        (out.rows(), out.cols()),
        "panel_gemm: output shape mismatch (expected {}×{}, got {}×{})",
        m,
        n,
        out.rows(),
        out.cols()
    );
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        // No product reads `alpha` here.
        alpha.assert_same_field(beta);
        let overwrite = alpha.is_one() && beta.is_zero();
        for i in 0..m {
            let row = out.row_slice_mut(i);
            if overwrite {
                for slot in row {
                    beta.assert_same_field(slot);
                    slot.clone_from(beta);
                }
            } else {
                scale_slice(row, beta);
            }
        }
        return;
    }
    let template = a.get(0, 0);
    panel_product(
        choice,
        &template,
        (m, k, n),
        (workspace, loan),
        record_observations,
        owned,
        (
            |left: &mut [_]| gather(a, &template, left),
            |right: &mut [_]| gather(b, &template, right),
        ),
        |coefficients, cell| {
            if owned || (alpha.is_one() && beta.is_zero()) {
                template.assert_same_field(alpha);
                template.assert_same_field(beta);
                scatter_owned(&template, coefficients, cell, out, owned);
            } else {
                *cell = scatter_scaled(
                    (alpha, beta),
                    &template,
                    coefficients,
                    std::mem::take(cell),
                    out,
                );
            }
        },
    );
}

#[cfg(not(verify_lean))]
#[allow(clippy::too_many_arguments)]
pub(super) fn panel_product<F: PanelCarrier, R>(
    choice: Routes,
    template: &F,
    (m, k, n): (usize, usize, usize),
    workspace: (&mut PanelWorkspace<F::Base>, Option<&mut BaseLoan>),
    record_observations: bool,
    owned: bool,
    (gather_a, gather_b): (
        impl FnOnce(&mut [FieldMatrix<F::Base>]),
        impl FnOnce(&mut [FieldMatrix<F::Base>]),
    ),
    scatter: impl FnOnce(&[FieldMatrix<F::Base>], &mut Vec<F::Base>) -> R,
) -> R {
    let (workspace, mut loan) = workspace;
    let d = template.relative_degree();
    if workspace.exact {
        #[cfg(feature = "parallel")]
        let workers = rayon::current_num_threads();
        #[cfg(not(feature = "parallel"))]
        let workers = 1;
        let base = template.coefficient(0);
        let needs = PanelNeeds {
            choice,
            degree: d,
            shape: (m, k, n),
            workers,
            base: (
                base.extension_degree(),
                base.gemm_capability_for(choice, m, k, n),
            ),
            presentation: match F::Base::zero_hint() {
                Some(_) => None,
                None => {
                    use super::PresentationCoordinates;
                    base.presentation_coordinates().map(|c| c.field_id())
                }
            },
        };
        workspace.keep_for(needs, loan.as_deref_mut());
    }
    let base_zero = template.coefficient(0).zero_like();
    // Gathering each operand right after sizing its planes is measurably
    // faster than sizing both operands first.
    let prepare = |panels: &mut Vec<FieldMatrix<F::Base>>, (rows, cols)| {
        if panels.len() != d || panels.iter().any(|p| p.shape() != (rows, cols)) {
            size_panels(panels, d, rows, cols, &base_zero);
        }
    };
    prepare(&mut workspace.a_panels, (m, k));
    gather_a(&mut workspace.a_panels);
    prepare(&mut workspace.b_panels, (k, n));
    gather_b(&mut workspace.b_panels);
    let Selection { algorithm, compact } = select_algorithm(
        choice,
        template,
        (m, k, n),
        workspace.algorithm,
        &mut workspace.compact,
    );
    // Compact evaluation fuses its products with the transforms of their rows.
    let batch = concurrent_kernel::<F::Base>(choice, d, algorithm, (m, k, n))
        .filter(|_| compact.is_none() || pooled_evaluation::<F::Base>(choice, (m, k, n), l2));
    if workspace.exact {
        let route = (algorithm, compact.is_some(), batch.is_some());
        workspace.keep_for_route(route, loan.as_deref_mut());
    }
    if compact.is_none() {
        if let Some(loan) = loan.as_deref_mut() {
            loan.compact = Default::default();
        }
    }
    let use_signed_fold = owned
        && algorithm == PanelAlgorithm::Karatsuba
        && choice.karatsuba_fold == crate::reference::KaratsubaFold::Automatic;
    let signed = if use_signed_fold {
        signed_modulus(template, d, &base_zero)
    } else {
        None
    };
    let mut base_products = 0;
    let coefficients = match (algorithm, &compact) {
        (PanelAlgorithm::Karatsuba, _) => {
            let buffers = &mut workspace.buffers;
            let coefficients = &mut workspace.coefficients;
            buffers.free.append(coefficients);
            karatsuba(
                choice,
                (&workspace.a_panels, &workspace.b_panels),
                &mut base_products,
                record_observations,
                batch.as_ref(),
                (buffers, loan),
                coefficients,
            );
            if let Some(signed) = &signed {
                fold_signed(signed, d, coefficients);
            } else {
                fold(template, d, coefficients, &base_zero, &mut workspace.cell);
            }
            coefficients
        }
        (PanelAlgorithm::EvaluationInterpolation, Some(residues)) => {
            compact_product(
                template,
                residues,
                (workspace, loan),
                &mut base_products,
                record_observations,
                batch.is_some(),
            );
            &mut workspace.coefficients
        }
        (PanelAlgorithm::EvaluationInterpolation, None) => {
            evaluation_product(
                choice,
                template,
                (workspace, loan),
                &mut base_products,
                record_observations,
                batch.as_ref().map(|batch| batch.multiply),
                l2,
            );
            &mut workspace.coefficients
        }
    };
    let mut cell = std::mem::take(&mut workspace.cell);
    let result = scatter(&coefficients[..d], &mut cell);
    workspace.cell = cell;
    #[cfg(any(test, feature = "test-support"))]
    if record_observations {
        #[cfg(test)]
        super::matrix::record_gemm_observation(|observation| {
            observation.signed_fold = Some(signed.is_some())
        });
        LAST_PANEL.set(Some(PanelRoute::Panels {
            relative_degree: d,
            base_products,
            algorithm,
            compact: compact.is_some(),
            concurrent: batch.is_some(),
        }));
    }
    result
}

#[cfg(not(verify_lean))]
fn scatter_owned<F: PanelCarrier>(
    template: &F,
    coefficients: &[FieldMatrix<F::Base>],
    cell: &mut Vec<F::Base>,
    out: &mut MatViewMut<'_, F>,
    owned: bool,
) {
    let n = out.cols();
    cell.resize_with(coefficients.len(), || template.coefficient(0).clone());
    let cell = &mut cell[..coefficients.len()]; // Expose the fixed degree to loop unrolling.
    for i in 0..out.rows() {
        for (j, slot) in out.row_slice_mut(i).iter_mut().enumerate() {
            if !owned {
                template.assert_same_field(slot);
            }
            for (dst, plane) in cell.iter_mut().zip(coefficients) {
                dst.clone_from(&plane.as_data_slice()[i * n + j]);
            }
            *slot = F::from_coefficients_unchecked(template, cell);
        }
    }
}

/// Writes `alpha * product + beta * out` into every cell.
///
/// Out of line, so that LLVM inlines the extension multiplications into the
/// cell loop; inside `panel_gemm_with_observations`, behind the owned-finish
/// branch, it emits them as calls. The relative degree read from `template`
/// is a constant for constant-degree carriers, and the cell held by value
/// keeps its length and pointer in registers.
#[cfg(not(verify_lean))]
#[inline(never)]
fn scatter_scaled<F: PanelCarrier>(
    (alpha, beta): (&F, &F),
    template: &F,
    coefficients: &[FieldMatrix<F::Base>],
    mut cell: Vec<F::Base>,
    out: &mut MatViewMut<'_, F>,
) -> Vec<F::Base> {
    let coefficients = &coefficients[..template.relative_degree()];
    let n = out.cols();
    for i in 0..out.rows() {
        for j in 0..n {
            cell.clear();
            cell.extend(
                coefficients
                    .iter()
                    .map(|c| c.as_data_slice()[i * n + j].clone()),
            );
            let product = F::from_coefficients_unchecked(template, &cell);
            let v = alpha.clone() * product + beta.clone() * out.get(i, j);
            out.set(i, j, v);
        }
    }
    cell
}

#[cfg(not(verify_lean))]
pub(crate) enum PanelDestination<'a> {
    Owned(Option<&'a mut WorkspacePart>),
    Fused(Option<&'a mut WorkspacePart>),
}

/// The [`FiniteField::try_panel_gemm`] body every carrier shares: runs
/// [`panel_gemm`] with the immediate base's workspace when [`panel_route`]
/// selects panels, and declines otherwise.
#[cfg(not(verify_lean))]
// Out of line, owned and fused calls share one instantiation per operand
// pair; `scatter_scaled` keeps the quotient multiplication in its cell loop.
#[inline(never)]
pub(crate) fn offer<F: PanelCarrier, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    choice: Routes,
    scalars: (&F, &F),
    (a, b): (&A, &B),
    out: &mut MatViewMut<'_, F>,
    threshold: PanelThreshold,
    record_observations: bool,
    destination: PanelDestination<'_>,
) -> bool {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if m == 0 || k == 0 || n == 0 {
        // No element to read the relative degree from; `panel_route`
        // reports such shapes as generic.
        return false;
    }
    let sample = a.get(0, 0);
    let fused = threshold == PanelThreshold::FusedStructural;
    let Some(forced) = panel_admission(choice, &sample, m, k, n, threshold, fused) else {
        return false;
    };
    let (owned, lent) = match destination {
        PanelDestination::Owned(lent) => (true, lent),
        PanelDestination::Fused(lent) => (false, lent),
    };
    let mut product = |workspace: &mut PanelWorkspace<F::Base>, loan: Option<&mut BaseLoan>| {
        workspace.set_algorithm(forced);
        panel_gemm_with_observations(
            choice,
            scalars,
            (a, b),
            out,
            (workspace, loan),
            record_observations,
            owned,
        );
    };
    if let Some(lent) = lent {
        if lent.from_idle && sample.resource_policy() == ResourcePolicy::Prohibit {
            // The operation's later products reuse this part, and it is freed
            // with the operation.
            *lent = WorkspacePart::default();
        }
        lent.get::<PanelWorkspace<F::Base>>()
            .with_loan(|workspace, loan| product(workspace, Some(loan)));
    } else {
        with_ordinary_panels::<F::Base, _>(sample.resource_policy(), product);
    }
    true
}

// Keep the default and carrier hook signatures identical, including the
// proof build in which both hooks are absent.
macro_rules! elimination_panel_hook {
    ($route:ident) => {
        /// Offers a fused panel product using the factorization's disjoint scratch.
        /// The default forwards to [`try_panel_gemm`](Self::try_panel_gemm), which
        /// declines with `false` and leaves `out` untouched for fields without panels.
        ///
        /// # Panics
        ///
        /// A panel implementation may panic on a shape or field mismatch or
        /// if forced evaluation requires more prime-subfield points.
        #[doc(hidden)]
        #[cfg(not(verify_lean))]
        #[inline]
        #[allow(clippy::too_many_arguments)]
        fn try_panel_gemm_with_workspace<A, B>(choice: $crate::reference::Routes,
            scalars: (&Self, &Self), a: &A, b: &B,
            out: &mut $crate::field::matrix::MatViewMut<'_, Self>,
            threshold: $crate::field::panel_gemm::PanelThreshold, observe: bool,
            workspace: &mut $crate::field::panel_gemm::WorkspacePart,
        ) -> bool
        where
            A: $crate::matrix_like::MatrixLike<Self> + ?Sized,
            B: $crate::matrix_like::MatrixLike<Self> + ?Sized,
        {
            $crate::field::panel_gemm::elimination_panel_hook!(@$route choice, scalars, a, b, out, threshold, observe, workspace)
        }
    };
    (@default $choice:ident, $s:ident, $a:ident, $b:ident, $out:ident, $threshold:ident, $observe:ident, $work:ident) => {{
        let _ = $work;
        Self::try_panel_gemm($choice, $s.0, $a, $b, $s.1, $out, $threshold, $observe)
    }};
    (@panels $choice:ident, $s:ident, $a:ident, $b:ident, $out:ident, $threshold:ident, $observe:ident, $work:ident) => {
        $crate::field::panel_gemm::offer($choice, $s,($a, $b), $out, $threshold, $observe,
            $crate::field::panel_gemm::PanelDestination::Fused(Some($work)))
    };
}
pub(crate) use elimination_panel_hook;

/// Expands, inside a carrier's `FiniteField` impl, to the
/// [`FiniteField::fused_panel_route`], [`FiniteField::try_panel_gemm`] and
/// [`FiniteField::try_panel_gemm_owned`]
/// overrides that select and offer panels, and the [`FiniteField::try_prepack_matvec`],
/// [`FiniteField::try_make_basis_reducer`] and
/// [`FiniteField::try_make_chain_poly_arith`] overrides that return
/// [`prepack_matvec`], [`make_basis_reducer`] and [`make_chain_poly_arith`].
/// Builds under `cfg(verify_lean)` keep the declining default.
macro_rules! panel_gemm_hook {
    () => {
        #[cfg(not(verify_lean))]
        #[inline]
        fn gemm_capability(
            _: $crate::reference::Routes,
            _m: usize,
            _k: usize,
            _n: usize,
        ) -> $crate::field::panel_gemm::GemmCapability {
            $crate::field::panel_gemm::GemmCapability {
                panels: true,
                ..$crate::field::panel_gemm::GemmCapability::PER_CELL
            }
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn fused_panel_route(
            &self,
            choice: $crate::reference::Routes,
            m: usize,
            k: usize,
            n: usize,
        ) -> $crate::field::panel_gemm::PanelRoute {
            $crate::field::panel_gemm::panel_route_with_policy(
                choice,
                self,
                m,
                k,
                n,
                $crate::field::panel_gemm::PanelThreshold::Structural,
                true,
            )
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_panel_gemm<A, B>(
            choice: $crate::reference::Routes,
            alpha: &Self,
            a: &A,
            b: &B,
            beta: &Self,
            out: &mut $crate::field::matrix::MatViewMut<'_, Self>,
            threshold: $crate::field::panel_gemm::PanelThreshold,
            record_observations: bool,
        ) -> bool
        where
            A: $crate::matrix_like::MatrixLike<Self> + ?Sized,
            B: $crate::matrix_like::MatrixLike<Self> + ?Sized,
        {
            $crate::field::panel_gemm::offer(
                choice,
                (alpha, beta),
                (a, b),
                out,
                threshold,
                record_observations,
                $crate::field::panel_gemm::PanelDestination::Fused(None),
            )
        }
        $crate::field::panel_gemm::elimination_panel_hook!(panels);
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_panel_gemm_owned<A, B>(
            choice: $crate::reference::Routes,
            a: &A,
            b: &B,
            zero: &Self,
            out: &mut $crate::field::matrix::MatViewMut<'_, Self>,
            threshold: $crate::field::panel_gemm::PanelThreshold,
            record_observations: bool,
            scratch: Option<&mut $crate::field::panel_gemm::WorkspacePart>,
        ) -> bool
        where
            A: $crate::matrix_like::MatrixLike<Self> + ?Sized,
            B: $crate::matrix_like::MatrixLike<Self> + ?Sized,
        {
            $crate::field::panel_gemm::offer(
                choice,
                (&zero.one_like(), zero),
                (a, b),
                out,
                threshold,
                record_observations,
                $crate::field::panel_gemm::PanelDestination::Owned(scratch),
            )
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_prepack_matvec<'a>(
            a: &[Self],
            m: usize,
            k: usize,
        ) -> Option<Box<dyn $crate::field::matrix::PackedMatvec<Self> + 'a>>
        where
            Self: 'a,
        {
            $crate::field::panel_gemm::prepack_matvec(a, m, k)
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_make_basis_reducer<'a>(
            choice: $crate::reference::Routes,
            n: usize,
        ) -> Option<Box<dyn $crate::field::matrix::BasisReducer<Self> + 'a>>
        where
            Self: 'a,
        {
            $crate::field::panel_gemm::make_basis_reducer(choice, n)
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_make_chain_poly_arith<'a>(
            choice: $crate::reference::Routes,
            n: usize,
        ) -> Option<Box<dyn $crate::field::matrix::ChainPolyArith<Self> + 'a>>
        where
            Self: 'a,
        {
            $crate::field::panel_gemm::make_chain_poly_arith(choice, n)
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn chain_poly_arith_available() -> bool {
            true
        }
    };
}
pub(crate) use panel_gemm_hook;

/// A carrier matrix held as its stacked coefficient panels
/// $[A_0; \dots; A_{d-1}]$, a `d·m × k` base-field matrix, with the base
/// field's own packed form of that stack when its hook accepts.
#[cfg(not(verify_lean))]
struct PanelMatvec<'a, F: PanelCarrier> {
    m: usize,
    d: usize,
    /// The zero of the matrix's field.
    template: F,
    stacked: FieldMatrix<F::Base>,
    packed: Option<Box<dyn crate::field::matrix::PackedMatvec<F::Base> + 'a>>,
    /// $-f_i$ for the low modulus coefficients $f_i$.
    neg_modulus: Vec<F::Base>,
    scratch: std::cell::RefCell<PanelMatvecScratch<F::Base>>,
}

/// Per-product buffers: one coefficient panel of `x`, one stacked base
/// product, the `2d - 1` unreduced convolution coefficients, one output cell
/// and the product slot of `mul_add_assign`.
#[cfg(not(verify_lean))]
struct PanelMatvecScratch<B: FiniteField> {
    x: FieldVec<B>,
    y: Vec<B>,
    convolution: Vec<B>,
    cell: Vec<B>,
    product: B,
}

/// The [`FiniteField::try_prepack_matvec`] body every carrier shares.
///
/// Splits the row-major `m × k` matrix `a` once into its `d` coefficient
/// panels over the immediate base field and stacks them. Each product
/// `A · x` is then `d` base-field products of the stack with the coefficient
/// panels $x_j$ of `x`, through the base field's own
/// [`FiniteField::try_prepack_matvec`] form where it accepts and
/// [`FieldMatrix::matvec`] where it declines; the products $A_i x_j$
/// accumulate into the coefficient of $t^{i+j}$, and the fold by the monic
/// modulus reduces degrees `d..2d-1`. A tower base recurses through its own
/// hook. Declines (`None`) for an empty shape.
///
/// # Panics
///
/// Packing panics when the entries of `a` mix fields, and each product
/// panics when an entry of `x` belongs to another field than `a`, as the
/// field arithmetic of [`FieldMatrix::matvec`] does.
///
/// # Complexity
///
/// Packing takes `O(d m k)` base operations. Each product takes $d^2 m k$
/// base multiply-adds in the base products plus $O(d k + d^2 m)$ base
/// operations for the gather, the accumulation, the fold and the scatter.
#[cfg(not(verify_lean))]
pub(crate) fn prepack_matvec<'a, F: PanelCarrier + 'a>(
    a: &[F],
    m: usize,
    k: usize,
) -> Option<Box<dyn crate::field::matrix::PackedMatvec<F> + 'a>> {
    debug_assert_eq!(a.len(), m * k);
    if m == 0 || k == 0 {
        return None;
    }
    let template = &a[0];
    let d = template.relative_degree();
    let zero = template.coefficient(0).zero_like();
    let mut stacked = FieldVec::zeros_from(d * m * k, &zero);
    let cells = stacked.as_mut_slice();
    for (cell, element) in a.iter().enumerate() {
        template.assert_same_field(element);
        for i in 0..d {
            cells[i * m * k + cell].clone_from(element.coefficient(i));
        }
    }
    let stacked = FieldMatrix::from_raw_parts(d * m, k, stacked);
    let packed = F::Base::try_prepack_matvec(stacked.as_data_slice(), d * m, k);
    let neg_modulus = (0..d).map(|i| -template.modulus_coefficient(i)).collect();
    let scratch = PanelMatvecScratch {
        x: FieldVec::zeros_from(k, &zero),
        y: vec![zero.clone(); d * m],
        convolution: vec![zero.clone(); (2 * d - 1) * m],
        cell: Vec::with_capacity(d),
        product: zero,
    };
    Some(Box::new(PanelMatvec {
        m,
        d,
        template: template.zero_like(),
        stacked,
        packed,
        neg_modulus,
        scratch: std::cell::RefCell::new(scratch),
    }))
}

#[cfg(not(verify_lean))]
impl<F: PanelCarrier> crate::field::matrix::PackedMatvec<F> for PanelMatvec<'_, F> {
    fn matvec(&self, x: &[F], out: &mut [F]) {
        let (m, d) = (self.m, self.d);
        debug_assert_eq!(out.len(), m);
        let template = &self.template;
        for element in x {
            template.assert_same_field(element);
        }
        let scratch = &mut *self.scratch.borrow_mut();
        let zero = template.coefficient(0).zero_like();
        for slot in &mut scratch.convolution {
            slot.clone_from(&zero);
        }
        for j in 0..d {
            for (slot, element) in scratch.x.as_mut_slice().iter_mut().zip(x) {
                slot.clone_from(element.coefficient(j));
            }
            match self.packed.as_ref() {
                Some(packed) => packed.matvec(scratch.x.as_slice(), &mut scratch.y),
                None => scratch
                    .y
                    .clone_from_slice(self.stacked.matvec(&scratch.x).as_slice()),
            }
            // A_i x_j is row block i of the stacked product; it lands on t^(i+j).
            for (sum, term) in scratch.convolution[j * m..(j + d) * m]
                .iter_mut()
                .zip(&scratch.y)
            {
                *sum += term;
            }
        }
        fold_convolution(
            &mut scratch.convolution,
            m,
            &self.neg_modulus,
            &mut scratch.product,
        );
        for (r, slot) in out.iter_mut().enumerate() {
            scratch.cell.clear();
            scratch
                .cell
                .extend((0..d).map(|s| scratch.convolution[s * m + r].clone()));
            *slot = F::from_coefficients_unchecked(template, &scratch.cell);
        }
    }
}

/// Fills `panels[i]` with the coefficients of $t^i$ of `view`.
#[cfg(not(verify_lean))]
fn gather<F: PanelCarrier, A: MatrixLike<F> + ?Sized>(
    view: &A,
    template: &F,
    panels: &mut [FieldMatrix<F::Base>],
) {
    let (rows, cols) = (view.rows(), view.cols());
    let mut take = |cell: usize, element: &F| {
        template.assert_same_field(element);
        for (i, panel) in panels.iter_mut().enumerate() {
            panel.as_data_mut_slice()[cell].clone_from(element.coefficient(i));
        }
    };
    for r in 0..rows {
        if let Some(row) = view.stored_row(r) {
            for (c, element) in row.iter().enumerate() {
                take(r * cols + c, element);
            }
        } else {
            (0..cols).for_each(|c| take(r * cols + c, &view.get(r, c)));
        }
    }
}

/// Evaluation rows (infinity last) and the row-major interpolation/fold map.
/// The modulus key includes the immediate base's field through its elements.
#[cfg(not(verify_lean))]
struct EvaluationPlan<B: FiniteField> {
    modulus: Vec<B>,
    evaluation: Vec<Vec<B>>,
    recombination: FieldMatrix<B>,
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> EvaluationPlan<B> {
    fn new<F: PanelCarrier<Base = B>>(sample: &F) -> Self {
        let d = sample.relative_degree();
        let q = 2 * d - 2;
        let r = q + 1;
        let zero = sample.coefficient(0).zero_like();
        let one = zero.one_like();
        let modulus: Vec<_> = (0..d).map(|i| sample.modulus_coefficient(i)).collect();
        let mut points = Vec::with_capacity(q);
        let mut point = zero.clone();
        for _ in 0..q {
            points.push(point.clone());
            point += &one;
        }
        let mut evaluation = Vec::with_capacity(r);
        for point in &points {
            let mut power = one.clone();
            evaluation.push(
                (0..d)
                    .map(|_| {
                        let value = power.clone();
                        power = power.clone() * point;
                        value
                    })
                    .collect(),
            );
        }
        let mut infinity = vec![zero.clone(); d];
        infinity[d - 1] = one.clone();
        evaluation.push(infinity);

        let interpolation = interpolation_matrix(&points, &zero);
        // Each row is one polynomial coefficient. Reuse the production
        // descending fold on these rows to compose it with interpolation.
        let mut rows: Vec<_> = interpolation
            .into_iter()
            .map(|row| FieldMatrix::from_raw_parts(1, r, row.into()))
            .collect();
        fold(sample, d, &mut rows, &zero, &mut Vec::new());
        let recombination = FieldMatrix::from_raw_parts(
            d,
            r,
            rows.iter()
                .take(d)
                .flat_map(|row| row.as_data_slice().iter().cloned())
                .collect(),
        );
        Self {
            modulus,
            evaluation,
            recombination,
        }
    }

    /// Whether the plan serves `sample`'s modulus and base policy. Products
    /// with the weights carry that policy into the result, and equality of
    /// elements ignores it.
    fn matches<F: PanelCarrier<Base = B>>(&self, sample: &F) -> bool {
        self.modulus.len() == sample.relative_degree()
            && self.modulus[0].resource_policy() == sample.coefficient(0).resource_policy()
            && self
                .modulus
                .iter()
                .enumerate()
                .all(|(i, f)| *f == sample.modulus_coefficient(i))
    }
}

/// The unfolded $(2d-1) \times (2d-1)$ interpolation matrix $W$ of
/// [`EvaluationPlan::new`], row-major, for the $q = 2d-2$ distinct finite
/// `points`: applied to the point products, finite points first and
/// infinity last, it gives the $2d-1$ coefficients of the polynomial product.
///
/// # Panics
///
/// Panics if two points coincide.
#[cfg(not(verify_lean))]
fn interpolation_matrix<B: FiniteField>(points: &[B], zero: &B) -> Vec<Vec<B>> {
    let q = points.len();
    let r = q + 1;
    let one = zero.one_like();
    // Each column reconstructs one point value. Subtracting x_j^q times
    // the finite Lagrange column from the infinity column removes the
    // known leading term before finite interpolation.
    let mut interpolation = vec![vec![zero.clone(); r]; r];
    interpolation[q][q] = one.clone();
    for (j, point) in points.iter().enumerate() {
        let mut polynomial = vec![zero.clone(); r];
        polynomial[0] = one.clone();
        let mut degree = 0;
        let mut denominator = one.clone();
        for (l, other) in points.iter().enumerate() {
            if j == l {
                continue;
            }
            for h in (0..=degree).rev() {
                polynomial[h + 1] = polynomial[h + 1].clone() + &polynomial[h];
                polynomial[h] = -polynomial[h].clone() * other;
            }
            degree += 1;
            denominator = denominator * (point.clone() - other);
        }
        let inverse = denominator.inv().expect("distinct evaluation points");
        let mut leading_value = one.clone();
        for _ in 0..q {
            leading_value *= point;
        }
        for h in 0..q {
            let weight = polynomial[h].clone() * &inverse;
            interpolation[h][j] = weight.clone();
            interpolation[h][q] = interpolation[h][q].clone() - weight * &leading_value;
        }
    }
    interpolation
}

#[cfg(not(verify_lean))]
fn size_panels<B: FiniteField>(
    panels: &mut Vec<FieldMatrix<B>>,
    count: usize,
    rows: usize,
    cols: usize,
    zero: &B,
) {
    panels.resize_with(count, FieldMatrix::empty_scratch);
    for panel in panels {
        panel.refill(rows, cols, zero.clone());
    }
}

#[cfg(not(verify_lean))]
fn scaled_add_assign<B: FiniteField>(dst: &mut [B], factor: &B, src: &[B], scratch: &mut B) {
    if factor.is_zero() {
        return;
    }
    if factor.is_one() {
        add_slices(dst, src);
    } else if (-factor.clone()).is_one() {
        sub_slices(dst, src);
    } else {
        for (x, y) in dst.iter_mut().zip(src) {
            x.mul_add_assign(factor, y, scratch);
        }
    }
}

#[cfg(not(verify_lean))]
fn evaluate<B: FiniteField>(
    out: &mut FieldMatrix<B>,
    panels: &[FieldMatrix<B>],
    weights: &[B],
    zero: &B,
    scratch: &mut B,
) {
    for x in out.as_data_mut_slice() {
        x.clone_from(zero);
    }
    for (panel, factor) in panels.iter().zip(weights) {
        scaled_add_assign(
            out.as_data_mut_slice(),
            factor,
            panel.as_data_slice(),
            scratch,
        );
    }
}

// Kept out of line: inlined, its pooled branch changes the code generated for
// the serial Karatsuba path of the caller.
#[cfg(not(verify_lean))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn evaluation_product<F: PanelCarrier>(
    choice: Routes,
    template: &F,
    (workspace, mut loan): (&mut PanelWorkspace<F::Base>, Option<&mut BaseLoan>),
    products: &mut usize,
    record_observations: bool,
    batch: Option<PanelProductBatch<F::Base>>,
    private_l2: impl FnOnce() -> usize,
) {
    let d = template.relative_degree();
    let r = 2 * d - 1;
    let zero = template.coefficient(0).zero_like();
    if !workspace
        .evaluation
        .as_ref()
        .is_some_and(|plan| plan.matches(template))
    {
        workspace.evaluation = Some(EvaluationPlan::new(template));
    }
    let plan = workspace.evaluation.as_ref().expect("evaluation plan");
    let (m, k) = workspace.a_panels[0].shape();
    let n = workspace.b_panels[0].cols();
    let slots = if batch.is_some() { r } else { 1 };
    size_panels(&mut workspace.evaluated_a, slots, m, k, &zero);
    size_panels(&mut workspace.evaluated_b, slots, k, n, &zero);
    size_panels(&mut workspace.coefficients, d, m, n, &zero);
    if let Some((batch, evaluate_in_pool)) = batch
        .zip(F::Base::CONCURRENT_PANEL_EVALUATION)
        .filter(|_| pooled_evaluation::<F::Base>(choice, (m, k, n), private_l2))
    {
        let parts = loan.map(|loan| loan.batch(r));
        *products += evaluate_in_pool(choice, workspace, &zero, batch, record_observations, parts);
        record_executed_panel_evaluation(record_observations, true);
        return;
    }
    let mut scratch = zero.clone();
    let evaluate_point = |weights: &[F::Base],
                          a: &mut FieldMatrix<F::Base>,
                          b: &mut FieldMatrix<F::Base>,
                          scratch: &mut F::Base| {
        evaluate(a, &workspace.a_panels, weights, &zero, scratch);
        evaluate(b, &workspace.b_panels, weights, &zero, scratch);
    };
    let mut fold_point = |j: usize, product: &FieldMatrix<F::Base>, scratch: &mut F::Base| {
        for (i, coefficient) in workspace.coefficients.iter_mut().enumerate() {
            scaled_add_assign(
                coefficient.as_data_mut_slice(),
                &plan.recombination.as_data_slice()[i * r + j],
                product.as_data_slice(),
                scratch,
            );
        }
    };
    if let Some(batch) = batch {
        for (j, weights) in plan.evaluation.iter().enumerate() {
            evaluate_point(
                weights,
                &mut workspace.evaluated_a[j],
                &mut workspace.evaluated_b[j],
                &mut scratch,
            );
        }
        let factors = workspace.evaluated_a.iter().zip(&workspace.evaluated_b);
        let values = workspace.buffers.batch(
            choice,
            batch,
            factors.map(|(a, b)| PanelProduct::new(a, b)),
            record_observations,
            loan.map(|loan| loan.batch(r)),
        );
        *products += values.len();
        for (j, product) in values.iter().enumerate() {
            fold_point(j, product, &mut scratch);
        }
        workspace.buffers.free.extend(values);
    } else {
        for (j, weights) in plan.evaluation.iter().enumerate() {
            evaluate_point(
                weights,
                &mut workspace.evaluated_a[0],
                &mut workspace.evaluated_b[0],
                &mut scratch,
            );
            let product = workspace.buffers.product(
                choice,
                &workspace.evaluated_a[0],
                &workspace.evaluated_b[0],
                record_observations,
                loan.as_deref_mut(),
            );
            *products += 1;
            fold_point(j, &product, &mut scratch);
            workspace.buffers.free.push(product);
        }
    }
    record_executed_panel_evaluation(record_observations, false);
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
pub(crate) fn parallel_evaluation_product<B: FiniteField>(
    choice: Routes,
    workspace: &mut PanelWorkspace<B>,
    zero: &B,
    batch: PanelProductBatch<B>,
    record_observations: bool,
    parts: Option<&mut [ProductParts]>,
) -> usize {
    use rayon::prelude::*;

    let plan = workspace.evaluation.as_ref().expect("evaluation plan");
    crate::field::matrix::exclude_pool_waits(|| {
        workspace
            .evaluated_a
            .par_iter_mut()
            .zip(&mut workspace.evaluated_b)
            .zip(&plan.evaluation)
            .for_each(|((a, b), weights)| {
                let mut scratch = zero.clone();
                evaluate(a, &workspace.a_panels, weights, zero, &mut scratch);
                evaluate(b, &workspace.b_panels, weights, zero, &mut scratch);
            });
    });
    let factors = workspace.evaluated_a.iter().zip(&workspace.evaluated_b);
    let values = workspace.buffers.batch(
        choice,
        batch,
        factors.map(|(a, b)| PanelProduct::new(a, b)),
        record_observations,
        parts,
    );
    crate::field::matrix::exclude_pool_waits(|| {
        workspace
            .coefficients
            .par_iter_mut()
            .enumerate()
            .for_each(|(i, coefficient)| {
                let mut scratch = zero.clone();
                for (factor, product) in plan.recombination.row(i).iter().zip(&values) {
                    scaled_add_assign(
                        coefficient.as_data_mut_slice(),
                        factor,
                        product.as_data_slice(),
                        &mut scratch,
                    );
                }
            });
    });
    let products = values.len();
    workspace.buffers.free.extend(values);
    products
}

/// Canonical residues of an [`EvaluationPlan`] for the modulus residues
/// it is keyed by. Point zero selects coefficient panel zero and infinity,
/// the last point, panel `d − 1`.
#[cfg(not(verify_lean))]
struct CompactPlan {
    modulus: Vec<u8>,
    /// The `d` weights of each point, infinity last.
    evaluation: Vec<Vec<u16>>,
    /// Interpolation composed with the fold, `d × (2d − 1)` row-major.
    recombination: Vec<u16>,
    /// The nonzero entries of `recombination`.
    recombination_terms: usize,
}

/// One worker's output rows in [`compact_product`]: its block index and
/// evaluated left rows, products, coefficient and evaluation sums and outputs.
#[cfg(not(verify_lean))]
type CompactRows<'a, B> = (
    ((usize, &'a mut [u8]), &'a mut [u8]),
    ((&'a mut [u16], &'a mut [u16]), Vec<&'a mut [B]>),
);

/// The plan in `slot`, rebuilt unless it matches `sample`'s modulus.
#[cfg(not(verify_lean))]
fn compact_plan<'a, F: PanelCarrier>(
    sample: &F,
    residues: &CompactResidues<F::Base>,
    slot: &'a mut Option<CompactPlan>,
) -> &'a CompactPlan {
    let d = sample.relative_degree();
    let residue = |i| (residues.residue)(&sample.modulus_coefficient(i));
    let current = slot.as_ref().is_some_and(|plan| {
        plan.modulus.len() == d && (0..d).all(|i| plan.modulus[i] == residue(i))
    });
    if !current {
        let plan = EvaluationPlan::new(sample);
        let canonical = |row: &[F::Base]| -> Vec<u16> {
            row.iter()
                .map(|x| u16::from((residues.residue)(x)))
                .collect()
        };
        let recombination = canonical(plan.recombination.as_data_slice());
        *slot = Some(CompactPlan {
            modulus: (0..d).map(residue).collect(),
            evaluation: plan.evaluation.iter().map(|w| canonical(w)).collect(),
            recombination_terms: recombination.iter().filter(|&&w| w != 0).count(),
            recombination,
        });
    }
    slot.as_ref().expect("compact plan")
}

/// Barrett reduction of a `u16` by an odd byte prime: the quotient estimate
/// `⌊t ⌊2¹⁶/p⌋ / 2¹⁶⌋` falls short of `⌊t/p⌋` by at most one for `t < 2¹⁶`.
#[cfg(not(verify_lean))]
#[derive(Clone, Copy)]
struct ByteReduction {
    p: u16,
    mu: u16,
}

#[cfg(not(verify_lean))]
impl ByteReduction {
    fn new(p: u8) -> Self {
        Self {
            p: u16::from(p),
            mu: gf2_kernels_simd::fp_small::barrett_mu_u16(p),
        }
    }

    #[inline(always)]
    fn reduce(self, t: u16) -> u8 {
        let q = ((u32::from(t) * u32::from(self.mu)) >> 16) as u16;
        let r = t - q * self.p;
        (if r >= self.p { r - self.p } else { r }) as u8
    }
}

/// `out[e] ← Σ_i weights[i] · source[i · stride + offset + e] mod p`, in
/// chunks of `sums.len()` `u16` lanes.
#[cfg(not(verify_lean))]
fn evaluate_residues(
    (source, stride, offset): (&[u8], usize, usize),
    weights: &[u16],
    reduction: ByteReduction,
    sums: &mut [u16],
    out: &mut [u8],
) {
    let width = sums.len();
    for (c, out) in out.chunks_mut(width).enumerate() {
        let start = offset + c * width;
        let sums = &mut sums[..out.len()];
        sums.fill(0);
        for (i, &weight) in weights.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let plane = &source[i * stride + start..][..out.len()];
            for (sum, &x) in sums.iter_mut().zip(plane) {
                *sum += weight * u16::from(x);
            }
        }
        for (dst, &sum) in out.iter_mut().zip(sums.iter()) {
            *dst = reduction.reduce(sum);
        }
    }
}

/// Evaluation and interpolation on byte residues. Both operands' panels are
/// encoded once, the right panels transposed, and each point evaluates in
/// `u16` lanes before one reduction. The retained `u16` buffer holds output
/// sums plus one evaluation chunk per interior point and row block. The base
/// field's row-panel product multiplies each pair of evaluations, and the
/// products accumulate, weighted by interpolation composed with the fold, in
/// `u16` sums reduced once per output coefficient. [`compact_residues`] bounds
/// every sum by `u16::MAX`.
///
/// With `parallel`, encoding and the right evaluations run as one task per
/// panel and point, then each worker takes a block of output rows through
/// every point.
#[cfg(not(verify_lean))]
#[inline(never)]
fn compact_product<F: PanelCarrier>(
    template: &F,
    residues: &CompactResidues<F::Base>,
    (workspace, loan): (&mut PanelWorkspace<F::Base>, Option<&mut BaseLoan>),
    products: &mut usize,
    record_observations: bool,
    parallel: bool,
) {
    let d = template.relative_degree();
    let r = 2 * d - 1;
    *products += r;
    let plan = compact_plan(template, residues, &mut workspace.compact);
    let (m, k) = workspace.a_panels[0].shape();
    let n = workspace.b_panels[0].cols();
    // Decoding overwrites every cell.
    let planes = &mut workspace.coefficients;
    if planes.len() != d || planes.iter().any(|c| c.shape() != (m, n)) {
        size_panels(planes, d, m, n, &template.coefficient(0).zero_like());
    }
    let reduction = ByteReduction::new(residues.modulus);
    let (mk, kn, mn) = (m * k, k * n, m * n);
    #[cfg(feature = "parallel")]
    let workers = if parallel {
        rayon::current_num_threads().clamp(1, m)
    } else {
        1
    };
    #[cfg(not(feature = "parallel"))]
    let workers = {
        let _ = parallel;
        1
    };
    let rows = m.div_ceil(workers);
    // An evaluation chunk keeps its d input bytes, u16 sum and output byte
    // per lane in half the L1d.
    let chunk = (crate::tuning::host_caches().l1d / 2 / (d + 3)).max(1);
    let evaluation_chunk = chunk.min(kn);
    let block_count = m.div_ceil(rows);
    let block_chunk = chunk.min(rows * k);
    let last_rows = m - (block_count - 1) * rows;
    let block_sums_len = (block_count - 1) * block_chunk + chunk.min(last_rows * k);
    let output_sums_len = d * mn;

    let bytes_len = d * mk + d * kn + (r - 2) * kn + mk + mn;
    let sums_len = output_sums_len + (r - 2) * evaluation_chunk + block_sums_len;
    // Overwrites every byte before reading it. The sums start at zero.
    let product: &mut dyn FnMut(&mut [u8], &mut [u16]) = &mut |bytes, sums| {
        let (output_sums, scratch) = sums.split_at_mut(output_sums_len);
        let (evaluation_sums, block_sums) = scratch.split_at_mut((r - 2) * evaluation_chunk);
        let (left, rest) = bytes.split_at_mut(d * mk);
        let (right, rest) = rest.split_at_mut(d * kn);
        let (evaluated, rest) = rest.split_at_mut((r - 2) * kn);
        let (left_rows, products) = rest.split_at_mut(mk);

        let encode_left = |(out, panel): (&mut [u8], &FieldMatrix<F::Base>)| {
            (residues.encode_left)(panel.as_data_slice(), out);
        };
        let encode_right = |(out, panel): (&mut [u8], &FieldMatrix<F::Base>)| {
            (residues.encode_right)(residues.choice, panel.as_data_slice(), k, n, out);
        };
        let evaluate_right = |right: &[u8], (out, j, sums): (&mut [u8], usize, &mut [u16])| {
            evaluate_residues((right, kn, 0), &plan.evaluation[j], reduction, sums, out);
        };
        let mut blocks: Vec<Vec<&mut [F::Base]>> = Vec::with_capacity(workers);
        {
            let mut planes: Vec<_> = workspace
                .coefficients
                .iter_mut()
                .map(|c| c.as_data_mut_slice().chunks_mut(rows * n))
                .collect();
            for _ in 0..m.div_ceil(rows) {
                blocks.push(
                    planes
                        .iter_mut()
                        .map(|p| p.next().expect("coefficient block"))
                        .collect(),
                );
            }
        }
        let block = |(left, right, evaluated): (&[u8], &[u8], &[u8]),
                     (((b, left_rows), products), ((sums, chunk_sums), mut out)): CompactRows<
            '_,
            F::Base,
        >| {
            let first = b * rows;
            let count = products.len() / n;
            for j in 0..r {
                let (left_point, right_point): (&[u8], _) = if j == 0 || j == r - 1 {
                    let i = if j == 0 { 0 } else { d - 1 };
                    (
                        &left[i * mk + first * k..][..count * k],
                        &right[i * kn..][..kn],
                    )
                } else {
                    evaluate_residues(
                        (left, mk, first * k),
                        &plan.evaluation[j],
                        reduction,
                        chunk_sums,
                        left_rows,
                    );
                    (&*left_rows, &evaluated[(j - 1) * kn..][..kn])
                };
                (residues.multiply)(
                    residues.choice,
                    left_point,
                    right_point,
                    (count, k, n),
                    products,
                );
                for (i, sums) in sums.chunks_exact_mut(count * n).enumerate() {
                    let weight = plan.recombination[i * r + j];
                    if weight != 0 {
                        for (sum, &x) in sums.iter_mut().zip(products.iter()) {
                            *sum += weight * u16::from(x);
                        }
                    }
                }
            }
            for (sums, out) in sums.chunks_exact(count * n).zip(out.iter_mut()) {
                (residues.decode)(sums, out);
            }
        };

        let a_panels = &workspace.a_panels;
        let b_panels = &workspace.b_panels;
        #[cfg(feature = "parallel")]
        if parallel {
            use rayon::prelude::*;
            crate::field::matrix::exclude_pool_waits(|| {
                rayon::join(
                    || left.par_chunks_mut(mk).zip(a_panels).for_each(encode_left),
                    || {
                        right
                            .par_chunks_mut(kn)
                            .zip(b_panels)
                            .for_each(encode_right)
                    },
                );
                let (left, right) = (&*left, &*right);
                evaluated
                    .par_chunks_mut(kn)
                    .zip(1..r - 1)
                    .zip(evaluation_sums.par_chunks_mut(evaluation_chunk))
                    .for_each(|((out, j), sums)| evaluate_right(right, (out, j, sums)));
                let evaluated = &*evaluated;
                let left_rows = left_rows.par_chunks_mut(rows * k).enumerate();
                left_rows
                    .zip(products.par_chunks_mut(rows * n))
                    .zip(
                        output_sums
                            .par_chunks_mut(rows * d * n)
                            .zip(block_sums.par_chunks_mut(block_chunk))
                            .zip(blocks),
                    )
                    .for_each(|task| block((left, right, evaluated), task));
            });
            return;
        }
        left.chunks_mut(mk).zip(a_panels).for_each(encode_left);
        right.chunks_mut(kn).zip(b_panels).for_each(encode_right);
        let (left, right) = (&*left, &*right);
        evaluated
            .chunks_mut(kn)
            .zip(1..r - 1)
            .zip(evaluation_sums.chunks_mut(evaluation_chunk))
            .for_each(|((out, j), sums)| evaluate_right(right, (out, j, sums)));
        let evaluated = &*evaluated;
        let left_rows = left_rows.chunks_mut(rows * k).enumerate();
        left_rows
            .zip(products.chunks_mut(rows * n))
            .zip(
                output_sums
                    .chunks_mut(rows * d * n)
                    .zip(block_sums.chunks_mut(block_chunk))
                    .zip(blocks),
            )
            .for_each(|task| block((left, right, evaluated), task));
    };
    if let Some(loan) = loan {
        // A holder keeps the capacity of its last product.
        let (bytes, sums) = &mut loan.compact;
        if bytes.capacity() != bytes_len {
            *bytes = vec![0; bytes_len];
        }
        if sums.capacity() == sums_len {
            sums.fill(0);
        } else {
            *sums = vec![0; sums_len];
        }
        product(bytes, sums);
    } else {
        (residues.buffers)(&mut |bytes, sums| {
            bytes.resize(bytes_len, 0);
            sums.clear();
            sums.resize(sums_len, 0);
            product(bytes, sums);
        });
    }
    record_executed_panel_evaluation(record_observations, parallel);
}

/// The `2d - 1` coefficient matrices of $(\sum_i a_i t^i)(\sum_j b_j t^j)$
/// from [`base_product_count`]`(d)` base products, counted in `products`.
#[cfg(not(verify_lean))]
fn karatsuba<B: FiniteField>(
    choice: Routes,
    (a, b): (&[FieldMatrix<B>], &[FieldMatrix<B>]),
    products: &mut usize,
    record_observations: bool,
    batch: Option<&ConcurrentProducts<B>>,
    (buffers, mut loan): (&mut PanelBuffers<B>, Option<&mut BaseLoan>),
    out: &mut Vec<FieldMatrix<B>>,
) {
    debug_assert!(out.is_empty());
    let d = a.len();
    debug_assert_eq!(d, b.len());
    match d {
        1 => {
            *products += 1;
            out.push(buffers.product(choice, &a[0], &b[0], record_observations, loan));
        }
        2 => {
            let pairs = [(0, 0), (0, 1), (1, 1)];
            let [p0, mut p1, p2] = terminal_products(
                choice,
                (a, b),
                pairs,
                batch,
                buffers,
                record_observations,
                loan.as_deref_mut(),
            );
            *products += pairs.len();
            p1 -= &p0;
            p1 -= &p2;
            out.extend([p0, p1, p2]);
        }
        3 => {
            let pairs = [(0, 0), (1, 1), (2, 2), (0, 1), (0, 2), (1, 2)];
            let [p0, p1, p2, mut p01, mut p02, mut p12] = terminal_products(
                choice,
                (a, b),
                pairs,
                batch,
                buffers,
                record_observations,
                loan.as_deref_mut(),
            );
            *products += pairs.len();
            p01 -= &p0;
            p01 -= &p1;
            p02 -= &p0;
            p02 -= &p2;
            p02 += &p1;
            p12 -= &p1;
            p12 -= &p2;
            buffers.free.push(p1);
            out.extend([p0, p01, p02, p12, p2]);
        }
        _ => {
            let h = d.div_ceil(2);
            let (a_lo, a_hi) = a.split_at(h);
            let (b_lo, b_hi) = b.split_at(h);
            karatsuba(
                choice,
                (a_lo, b_lo),
                products,
                record_observations,
                batch,
                (buffers, loan.as_deref_mut()),
                out,
            );
            let mut high = Vec::new();
            karatsuba(
                choice,
                (a_hi, b_hi),
                products,
                record_observations,
                batch,
                (buffers, loan.as_deref_mut()),
                &mut high,
            );
            let a_mid: Vec<_> = (0..h).map(|i| buffers.sum(&a_lo[i], a_hi.get(i))).collect();
            let b_mid: Vec<_> = (0..h).map(|i| buffers.sum(&b_lo[i], b_hi.get(i))).collect();
            let mut mid = Vec::new();
            karatsuba(
                choice,
                (&a_mid, &b_mid),
                products,
                record_observations,
                batch,
                (buffers, loan),
                &mut mid,
            );
            buffers.free.extend(a_mid);
            buffers.free.extend(b_mid);
            for (i, term) in mid.iter_mut().enumerate() {
                *term -= &out[i];
                if let Some(high_term) = high.get(i) {
                    *term -= high_term;
                }
            }
            out.reserve_exact(1 + high.len());
            let mut middle = mid.into_iter();
            for (target, term) in out[h..].iter_mut().zip(middle.by_ref()) {
                *target += &term;
                buffers.free.push(term);
            }
            // The middle product owns slot 2h - 1, between low and high.
            out.push(middle.next().expect("middle plane between low and high"));
            out.extend(high);
            for (target, term) in out[2 * h..].iter_mut().zip(middle) {
                *target += &term;
                buffers.free.push(term);
            }
        }
    }
}

#[cfg(not(verify_lean))]
fn terminal_products<B: FiniteField, const N: usize>(
    choice: Routes,
    (a, b): (&[FieldMatrix<B>], &[FieldMatrix<B>]),
    pairs: [(usize, usize); N],
    batch: Option<&ConcurrentProducts<B>>,
    buffers: &mut PanelBuffers<B>,
    record_observations: bool,
    mut loan: Option<&mut BaseLoan>,
) -> [FieldMatrix<B>; N] {
    let Some((batch, width)) = batch.and_then(|batch| batch.width(N).map(|w| (batch, w))) else {
        return pairs.map(|(i, j)| {
            if i == j {
                return buffers.product(
                    choice,
                    &a[i],
                    &b[i],
                    record_observations,
                    loan.as_deref_mut(),
                );
            }
            let left = buffers.sum(&a[i], Some(&a[j]));
            let right = buffers.sum(&b[i], Some(&b[j]));
            let out = buffers.product(
                choice,
                &left,
                &right,
                record_observations,
                loan.as_deref_mut(),
            );
            buffers.free.extend([left, right]);
            out
        });
    };
    let mut values = Vec::with_capacity(N);
    for wave in pairs.chunks(width) {
        let sums: Vec<_> = wave
            .iter()
            .map(|&(i, j)| {
                let mut product = PanelProduct::new(&a[i], &b[i]);
                if i != j {
                    product.left = Cow::Owned(buffers.sum(&a[i], Some(&a[j])));
                    product.right = Cow::Owned(buffers.sum(&b[i], Some(&b[j])));
                }
                product
            })
            .collect();
        let parts = loan.as_deref_mut().map(|loan| loan.batch(wave.len()));
        values.extend(buffers.batch(
            choice,
            batch.multiply,
            sums.into_iter(),
            record_observations,
            parts,
        ));
    }
    values.try_into().expect("one output per base product")
}

/// Rewrites $t^h$ for $h \ge d$ by $t^d = -\sum_{i<d} f_i t^i$, from the top
/// coefficient down, leaving the reduced coefficients in `coefficients[..d]`.
#[cfg(not(verify_lean))]
fn fold<F: PanelCarrier>(
    template: &F,
    d: usize,
    coefficients: &mut [FieldMatrix<F::Base>],
    zero: &F::Base,
    negated: &mut Vec<F::Base>,
) {
    // A quadratic has one high plane. Keep both factors local so fixed moduli
    // specialize the multiply-add in the cell loop.
    let quadratic;
    let negated = if d == 2 {
        quadratic = [
            -template.modulus_coefficient(0),
            -template.modulus_coefficient(1),
        ];
        quadratic.as_slice()
    } else {
        negated.clear();
        negated.extend((0..d).map(|i| -template.modulus_coefficient(i)));
        negated.as_slice()
    };
    let mut scratch = zero.clone();
    for high in (d..coefficients.len()).rev() {
        let (low, top) = coefficients.split_at_mut(high);
        let top = &top[0];
        for (i, factor) in negated.iter().enumerate() {
            if factor.is_zero() {
                continue;
            }
            let target = &mut low[high - d + i];
            for (x, y) in target
                .as_data_mut_slice()
                .iter_mut()
                .zip(top.as_data_slice())
            {
                x.mul_add_assign(factor, y, &mut scratch);
            }
        }
    }
}

#[derive(Clone, Copy)]
#[cfg(not(verify_lean))]
enum Sign {
    Plus,
    Minus,
}

#[cfg(not(verify_lean))]
fn signed_modulus<F: PanelCarrier>(
    template: &F,
    d: usize,
    zero: &F::Base,
) -> Option<Vec<(usize, Sign)>> {
    let one = zero.one_like();
    let minus_one = -one.clone();
    let mut terms = Vec::new();
    for i in 0..d {
        let factor = -template.modulus_coefficient(i);
        if factor.is_zero() {
            continue;
        }
        let sign = if factor == one {
            Sign::Plus
        } else if factor == minus_one {
            Sign::Minus
        } else {
            return None;
        };
        terms.push((i, sign));
    }
    Some(terms)
}

#[cfg(not(verify_lean))]
fn fold_signed<B: FiniteField>(
    signed: &[(usize, Sign)],
    d: usize,
    coefficients: &mut [FieldMatrix<B>],
) {
    for high in (d..coefficients.len()).rev() {
        let (low, top) = coefficients.split_at_mut(high);
        for &(i, sign) in signed {
            let target = &mut low[high - d + i];
            match sign {
                Sign::Plus => *target += &top[0],
                Sign::Minus => *target -= &top[0],
            }
        }
    }
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BaseBatch {
    #[default]
    Outside,
    Parallel(usize),
    PrimeMultiWave,
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
thread_local! {
    static BASE_BATCH: std::cell::Cell<BaseBatch> = const { std::cell::Cell::new(BaseBatch::Outside) };
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
pub(crate) fn in_parallel_base_batch() -> bool {
    BASE_BATCH.get() != BaseBatch::Outside
}

/// Whether the current prime GEMM is part of a batch with `1 < workers < pairs`.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(crate) fn in_multi_wave_base_batch() -> bool {
    #[cfg(feature = "parallel")]
    {
        BASE_BATCH.get() == BaseBatch::PrimeMultiWave
    }
    #[cfg(not(feature = "parallel"))]
    {
        false
    }
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
pub(crate) fn with_base_batch<T>(
    prime_multi_wave: bool,
    workers: usize,
    multiply: impl FnOnce() -> T,
) -> T {
    let batch = if prime_multi_wave {
        BaseBatch::PrimeMultiWave
    } else {
        BaseBatch::Parallel(workers)
    };
    BASE_BATCH.with(|slot| {
        scoped(slot, batch, |_| {
            RETENTION_DISABLED.with(|flag| scoped(flag, true, |_| multiply()))
        })
    })
}

/// Workers available to one member of the current ordered batch.
#[cfg(all(feature = "parallel", feature = "simd", not(verify_lean)))]
pub(crate) fn base_product_workers() -> usize {
    match BASE_BATCH.get() {
        BaseBatch::Outside => rayon::current_num_threads(),
        BaseBatch::Parallel(workers) => workers,
        BaseBatch::PrimeMultiWave => 1,
    }
}

#[cfg(all(test, feature = "parallel", not(verify_lean)))]
#[test]
fn base_batch_restores_context_on_unwind() {
    assert!(!in_parallel_base_batch());
    assert!(!RETENTION_DISABLED.get());
    with_base_batch(true, 1, || {
        assert!(in_parallel_base_batch());
        #[cfg(feature = "simd")]
        assert!(in_multi_wave_base_batch());
        #[cfg(feature = "simd")]
        assert_eq!(base_product_workers(), 1);
        assert!(RETENTION_DISABLED.get());
        let panic = std::panic::catch_unwind(|| {
            with_base_batch(false, 2, || {
                assert!(in_parallel_base_batch());
                #[cfg(feature = "simd")]
                assert!(!in_multi_wave_base_batch());
                #[cfg(feature = "simd")]
                assert_eq!(base_product_workers(), 2);
                std::panic::resume_unwind(Box::new(()));
            });
        });
        assert!(panic.unwrap_err().is::<()>());
        assert!(in_parallel_base_batch());
        #[cfg(feature = "simd")]
        assert!(in_multi_wave_base_batch());
        #[cfg(feature = "simd")]
        assert_eq!(base_product_workers(), 1);
        assert!(RETENTION_DISABLED.get());
    });
    assert!(!in_parallel_base_batch());
    assert!(!RETENTION_DISABLED.get());
}

/// Runs independent base GEMMs in the caller's pool and returns their results in pair order.
/// With `parts`, the product of pair `i` runs on `parts[i]` alone, on whichever
/// worker runs it; without, each product draws its buffers as a lone product.
///
/// # Panics
///
/// Each pair has the same shape and field requirements as [`crate::field::matrix::gemm`].
/// Panics if `parts` holds a different number of entries than `pairs`.
#[cfg(all(feature = "parallel", not(verify_lean)))]
pub fn parallel_base_products<B: FiniteField>(
    pairs: &[(&FieldMatrix<B>, &FieldMatrix<B>)],
    record_observations: bool,
    parts: Option<&mut [ProductParts]>,
) -> Vec<FieldMatrix<B>> {
    let mut products: Vec<_> = pairs.iter().map(|(a, b)| PanelProduct::new(a, b)).collect();
    parallel_base_products_dispatch(Routes::AUTOMATIC, &mut products, record_observations, parts)
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
pub(crate) fn parallel_base_products_dispatch<B: FiniteField>(
    choice: Routes,
    products: &mut [PanelProduct<'_, B>],
    record_observations: bool,
    parts: Option<&mut [ProductParts]>,
) -> Vec<FieldMatrix<B>> {
    use rayon::prelude::*;

    let pool = rayon::current_num_threads();
    let workers = (pool / products.len().max(1)).max(1);
    let prime_multi_wave = cfg!(feature = "simd")
        && B::CONCURRENT_PANEL_PRODUCTS.is_some()
        && (2..products.len()).contains(&pool);
    #[cfg(test)]
    let omit_loan = super::matrix::gemm_loan_is_omitted();
    let run = |(product, parts): (&mut PanelProduct<'_, B>, Option<&mut ProductParts>)| {
        let multiply = || {
            multiply_base(
                choice,
                &product.left,
                &product.right,
                product.out.take(),
                &mut product.transpose,
                record_observations,
                parts,
            )
        };
        #[cfg(test)]
        let multiply = || super::matrix::with_gemm_loan_mode(omit_loan, multiply);
        // Nested extension products check out no idle part of the worker:
        // they run on the lent parts or call-local buffers.
        with_base_batch(prime_multi_wave, workers, multiply)
    };
    let batch = || match parts {
        Some(parts) => {
            assert_eq!(parts.len(), products.len(), "one lent part per product");
            let tasks = products.par_iter_mut().zip(parts.par_iter_mut().map(Some));
            crate::field::matrix::map_pool_tasks(tasks, run)
        }
        None => {
            let tasks = products.par_iter_mut().map(|product| (product, None));
            crate::field::matrix::map_pool_tasks(tasks, run)
        }
    };
    #[cfg(any(test, feature = "test-support"))]
    if !record_observations {
        // Prime kernels can write the GEMM frame even for a quiet product.
        return crate::field::matrix::observe_gemm(batch).0;
    }
    batch()
}

#[cfg(not(verify_lean))]
fn multiply_base<B: FiniteField>(
    choice: Routes,
    x: &FieldMatrix<B>,
    y: &FieldMatrix<B>,
    out: Option<FieldMatrix<B>>,
    transpose: &mut Option<FieldMatrix<B>>,
    record_observations: bool,
    parts: Option<&mut ProductParts>,
) -> FieldMatrix<B> {
    assert_eq!(x.cols(), y.rows());
    if x.is_empty() || y.is_empty() {
        return crate::field::matrix::gemm_native(&choice, x, y);
    }
    let zero = x.as_data_slice()[0].zero_like();
    let mut out = if let Some(mut out) = out {
        if out.shape() == (x.rows(), y.cols()) {
            out.as_data_mut_slice().fill(zero.clone());
        } else {
            out.refill(x.rows(), y.cols(), zero.clone());
        }
        out
    } else {
        FieldMatrix::new(x.rows(), y.cols(), zero.clone())
    };
    // A nested extension base takes its own panel route on the lent panels.
    let parts = parts.map_or((None, None), |parts| {
        (Some(&mut parts.panels), Some(&mut parts.fields))
    });
    if record_observations {
        gemm_nonempty_into::<B, RecordObservations>(
            &choice,
            (x, y),
            &zero,
            &mut out,
            transpose,
            PanelThreshold::Structural,
            parts,
        );
    } else {
        gemm_nonempty_into::<B, QuietObservations>(
            &choice,
            (x, y),
            &zero,
            &mut out,
            transpose,
            PanelThreshold::Structural,
            parts,
        );
    }
    out
}

// Both records belong to the calling thread: an observed product writes them
// after its concurrent base products have joined. A nested product that ran on
// a pool worker writes that worker's records.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_PANEL: std::cell::Cell<Option<PanelRoute>> = const { std::cell::Cell::new(None) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_PANEL_EVALUATION_PARALLEL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(not(verify_lean))]
#[inline]
fn record_executed_panel_evaluation(observe: bool, parallel: bool) {
    #[cfg(any(test, feature = "test-support"))]
    if observe {
        LAST_PANEL_EVALUATION_PARALLEL.set(Some(parallel));
    }
    let _ = (observe, parallel);
}

/// Whether the last observed point evaluation and fold on this thread ran in
/// parallel, or `None` if neither ran since [`reset_panel_observation`].
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
#[must_use]
pub fn last_panel_evaluation_parallel() -> Option<bool> {
    LAST_PANEL_EVALUATION_PARALLEL.get()
}

/// Clears this thread's test-support observations of the last completed
/// [`panel_gemm`] call and its point evaluation and fold.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
pub fn reset_panel_observation() {
    LAST_PANEL.set(None);
    LAST_PANEL_EVALUATION_PARALLEL.set(None);
}

/// The route of this thread's last completed [`panel_gemm`] call since
/// [`reset_panel_observation`], with the base products it actually ran;
/// `None` when none completed. A tower's outermost call completes last.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
#[cfg(not(verify_lean))]
pub fn last_panel_observation() -> Option<PanelRoute> {
    LAST_PANEL.get()
}

/// The [`FiniteField::try_make_basis_reducer`] body every carrier shares.
///
/// When the shared packed-power table fits, the reducer stores one exponent
/// per column entry and one inverse pivot exponent per column. Elimination
/// accumulates products in prime-coordinate lanes, starting each column at
/// its first nonzero row.
///
/// On the panel route, a carrier vector of order `n` is a base vector of order `d·n`, coefficient
/// panel `s` at offsets `s·n..(s+1)·n`. A basis column $b$ with pivot row $r$
/// is pushed as the `d` base columns $t^s b / b_r$, `s < d`, each with pivot
/// value 1 at base row `s·n + r`; they span the carrier line of $b$ over the
/// base field and agree with the unit vectors on row $r$'s coefficients. A
/// carrier reduction is then one base reduction through the base field's own
/// [`FiniteField::try_make_basis_reducer`] form, or the scalar elimination
/// with cached pivot inverses where that hook declines, and the `d` base
/// coefficients of column $b$ give its carrier coefficient after one
/// multiplication by the cached $b_r^{-1}$. Declines (`None`) for `n == 0`.
///
/// # Panics
///
/// Pushing a column or reducing a vector with an entry of another field
/// than the first pushed column panics, as the field arithmetic of the
/// scalar elimination does.
///
/// # Complexity
///
/// The table route encodes `n` entries per push and accumulates at most `n·c`
/// packed products for a reduction against `c` columns.
/// On the panel route, pushing a column takes `n` carrier multiplications and $O(d^2 n)$ base
/// operations. Reducing against `c` columns takes the base reduction of a
/// `d·n` vector against `d·c` columns, $d^2 n c$ base multiply-adds, plus
/// $O(d n)$ base operations and `c` carrier multiplications.
#[cfg(not(verify_lean))]
pub(crate) fn make_basis_reducer<'a, F: PanelCarrier + 'a>(
    choice: Routes,
    n: usize,
) -> Option<Box<dyn crate::field::matrix::BasisReducer<F> + 'a>> {
    if n == 0 {
        return None;
    }
    Some(Box::new(PanelBasisReducer::<'a, F> {
        choice,
        n,
        state: None,
    }))
}

/// The basis of [`make_basis_reducer`]; its base storage is sized by the
/// first pushed column, whose element supplies the field.
#[cfg(not(verify_lean))]
struct PanelBasisReducer<'a, F: PanelCarrier> {
    choice: Routes,
    n: usize,
    state: Option<BasisState<'a, F>>,
}

#[cfg(not(verify_lean))]
enum BasisState<'a, F: PanelCarrier> {
    Powers(TableBasis<F>),
    Panels(PanelBasisState<'a, F>),
}

#[cfg(not(verify_lean))]
struct TableBasis<F> {
    zero: F,
    tables: StoredTable,
    columns: Vec<LogColumn>,
}

#[cfg(not(verify_lean))]
struct LogColumn {
    logs: Vec<u32>,
    first_nonzero: usize,
    pivot_inverse: u32,
}

#[cfg(not(verify_lean))]
const FIELD_MISMATCH: &str = "extension arithmetic requires one algebraic field";

#[cfg(not(verify_lean))]
impl<F: PanelCarrier> TableBasis<F> {
    fn push(&mut self, col: &[F], pivot: usize) {
        let choice = coordinates(&self.zero).expect("table has coordinates");
        let column = with_coordinates!(choice, |codec| {
            let t = self.tables.table(codec.presentation());
            let logs: Vec<_> = col
                .iter()
                .map(|v| codec.log(t, v).expect(FIELD_MISMATCH))
                .collect();
            assert_ne!(logs[pivot], t.zero_log(), "basis pivot must be nonzero");
            LogColumn {
                first_nonzero: logs
                    .iter()
                    .position(|&x| x != t.zero_log())
                    .expect("nonzero pivot"),
                pivot_inverse: t.period() - logs[pivot],
                logs,
            }
        });
        self.columns.push(column);
    }

    fn reduce(&self, v: &[F], pivots: &[usize]) -> (Vec<F>, Vec<F>) {
        with_coordinates!(
            coordinates(&self.zero).expect("table has coordinates"),
            |codec| self.reduce_with(v, pivots, codec)
        )
    }

    fn reduce_with(
        &self,
        v: &[F],
        pivots: &[usize],
        codec: impl PowerCoordinates<F>,
    ) -> (Vec<F>, Vec<F>) {
        let t = self.tables.table(codec.presentation());
        let mut sums: Vec<_> = v
            .iter()
            .map(|v| t.power(codec.log(t, v).expect(FIELD_MISMATCH)))
            .collect();
        let mut coeffs = Vec::with_capacity(pivots.len());
        for (i, (columns, pivots)) in self
            .columns
            .chunks(t.chunk)
            .zip(pivots.chunks(t.chunk))
            .enumerate()
        {
            if i > 0 {
                for sum in &mut sums {
                    *sum = t.reduce(*sum);
                }
            }
            for (col, &pivot) in columns.iter().zip(pivots) {
                let log = t.log_sum(sums[pivot]);
                if log == t.zero_log() {
                    coeffs.push(self.zero.clone());
                    continue;
                }
                let exponent = log + col.pivot_inverse;
                let factor = if exponent >= t.period() {
                    exponent - t.period()
                } else {
                    exponent
                };
                coeffs.push(codec.element(t, t.power(factor), t.lanes));
                let negative = t.negate_log(factor);
                let first = col.first_nonzero;
                let powers = t.powers();
                for (sum, &a) in sums[first..].iter_mut().zip(&col.logs[first..]) {
                    *sum += PackedPowers::product_in(powers, a, negative);
                }
            }
        }
        let residual = sums
            .into_iter()
            .map(|sum| codec.element(t, sum, t.lanes))
            .collect();
        (residual, coeffs)
    }
}

#[cfg(not(verify_lean))]
struct PanelBasisState<'a, F: PanelCarrier> {
    d: usize,
    template: F,
    base: Box<dyn crate::field::matrix::BasisReducer<F::Base> + 'a>,
    base_pivots: Vec<usize>,
    /// $-f_i$ for the low modulus coefficients $f_i$.
    neg_modulus: Vec<F::Base>,
    /// $b_r^{-1}$ for each carrier column $b$ with pivot row $r$.
    pivot_inverses: Vec<F>,
}

/// Scalar elimination over a base field whose own reducer hook declines.
#[cfg(not(verify_lean))]
struct ScalarBasis<B: FiniteField> {
    choice: Routes,
    columns: Vec<FieldVec<B>>,
    pivot_inverses: Vec<B>,
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> crate::field::matrix::BasisReducer<B> for ScalarBasis<B> {
    fn push_col(&mut self, col: &[B]) {
        let pivot_row = col
            .iter()
            .position(|c| !c.is_zero())
            .expect("ScalarBasis::push_col: column must have a non-zero entry");
        self.push_col_with_pivot_row(col, pivot_row);
    }

    fn push_col_with_pivot_row(&mut self, col: &[B], pivot_row: usize) {
        self.pivot_inverses.push(
            col[pivot_row]
                .inv()
                .expect("ScalarBasis: pivot value must be non-zero"),
        );
        self.columns.push(FieldVec::from(clone_slice(col, 0)));
    }

    fn reduce(&self, v: &[B], pivot_row_of_col: &[usize]) -> (Vec<B>, Vec<B>) {
        let (residual, coeffs) = crate::field::charpoly::reduce_with_pivot_inverses(
            self.choice,
            v,
            &self.columns,
            pivot_row_of_col,
            Some(&self.pivot_inverses),
        );
        (residual.into(), coeffs)
    }

    fn len(&self) -> usize {
        self.columns.len()
    }
}

#[cfg(not(verify_lean))]
impl<'a, F: PanelCarrier + 'a> crate::field::matrix::BasisReducer<F> for PanelBasisReducer<'a, F> {
    fn push_col(&mut self, col: &[F]) {
        let pivot_row = col
            .iter()
            .position(|c| !c.is_zero())
            .expect("PanelBasisReducer::push_col: column must have a non-zero entry");
        self.push_col_with_pivot_row(col, pivot_row);
    }

    fn push_col_with_pivot_row(&mut self, col: &[F], pivot_row: usize) {
        let n = self.n;
        debug_assert_eq!(col.len(), n);
        let state = self.state.get_or_insert_with(|| {
            let sample = &col[pivot_row];
            let budget = self.choice.table_budget;
            // The slot belongs to the handle of the element that is kept.
            let zero = sample.zero_like();
            if let Some(tables) = coordinates(&zero).and_then(|codec| {
                with_coordinates!(codec, |c| c.tables(budget).map(PackedTable::stored))
            }) {
                return BasisState::Powers(TableBasis {
                    zero,
                    tables,
                    columns: Vec::new(),
                });
            }
            let d = sample.relative_degree();
            let base = F::Base::try_make_basis_reducer(self.choice, d * n).unwrap_or_else(|| {
                Box::new(ScalarBasis {
                    choice: self.choice,
                    columns: Vec::new(),
                    pivot_inverses: Vec::new(),
                })
            });
            BasisState::Panels(PanelBasisState {
                d,
                template: sample.zero_like(),
                base,
                base_pivots: Vec::new(),
                neg_modulus: (0..d).map(|i| -sample.modulus_coefficient(i)).collect(),
                pivot_inverses: Vec::new(),
            })
        });
        let state = match state {
            BasisState::Powers(basis) => return basis.push(col, pivot_row),
            BasisState::Panels(state) => state,
        };
        let d = state.d;
        let pivot_inverse = col[pivot_row]
            .inv()
            .expect("PanelBasisReducer: pivot value must be non-zero");
        let base_zero = state.template.coefficient(0).zero_like();
        let mut column = vec![base_zero.clone(); d * n];
        for (row, element) in col.iter().enumerate() {
            state.template.assert_same_field(element);
            let normalized = element.clone() * &pivot_inverse;
            for s in 0..d {
                column[s * n + row].clone_from(normalized.coefficient(s));
            }
        }
        let mut product = base_zero.clone();
        for s in 0..d {
            state
                .base
                .push_col_with_pivot_row(&column, s * n + pivot_row);
            state.base_pivots.push(s * n + pivot_row);
            if s + 1 == d {
                break;
            }
            // column <- t · column, with t^d = -Σ f_i t^i.
            for row in 0..n {
                let top = column[(d - 1) * n + row].clone();
                for i in (1..d).rev() {
                    let lower = column[(i - 1) * n + row].clone();
                    column[i * n + row] = lower;
                }
                column[row].clone_from(&base_zero);
                if !top.is_zero() {
                    for (i, neg_f) in state.neg_modulus.iter().enumerate() {
                        column[i * n + row].mul_add_assign(&top, neg_f, &mut product);
                    }
                }
            }
        }
        state.pivot_inverses.push(pivot_inverse);
    }

    fn reduce(&self, v: &[F], pivot_row_of_col: &[usize]) -> (Vec<F>, Vec<F>) {
        let n = self.n;
        debug_assert_eq!(v.len(), n);
        let Some(state) = self.state.as_ref() else {
            debug_assert!(pivot_row_of_col.is_empty());
            return (clone_slice(v, 0), Vec::new());
        };
        let state = match state {
            BasisState::Powers(basis) => return basis.reduce(v, pivot_row_of_col),
            BasisState::Panels(state) => state,
        };
        let d = state.d;
        debug_assert!(pivot_row_of_col
            .iter()
            .enumerate()
            .all(|(j, &r)| state.base_pivots[j * d] == r));
        let base_zero = state.template.coefficient(0).zero_like();
        let mut gathered = vec![base_zero; d * n];
        for (row, element) in v.iter().enumerate() {
            state.template.assert_same_field(element);
            for s in 0..d {
                gathered[s * n + row].clone_from(element.coefficient(s));
            }
        }
        let (residual, base_coeffs) = state.base.reduce(&gathered, &state.base_pivots);
        let mut cell = Vec::with_capacity(d);
        let mut element = |coefficients: &mut dyn Iterator<Item = &F::Base>| {
            cell.clear();
            cell.extend(coefficients.cloned());
            F::from_coefficients_unchecked(&state.template, &cell)
        };
        let residual = (0..n)
            .map(|row| element(&mut (0..d).map(|s| &residual[s * n + row])))
            .collect();
        let coeffs = base_coeffs
            .chunks_exact(d)
            .zip(&state.pivot_inverses)
            .map(|(chunk, inverse)| {
                if chunk.iter().all(FiniteField::is_zero) {
                    state.template.clone()
                } else {
                    element(&mut chunk.iter()) * inverse
                }
            })
            .collect();
        (residual, coeffs)
    }

    fn len(&self) -> usize {
        self.state.as_ref().map_or(0, |s| match s {
            BasisState::Panels(p) => p.pivot_inverses.len(),
            BasisState::Powers(b) => b.columns.len(),
        })
    }
}

/// Reduces the `2d - 1` unreduced coefficient blocks of `convolution`, block
/// `s` at `s·m..(s+1)·m`, by the monic modulus whose low coefficients are
/// $-$`neg_modulus`, leaving the result in blocks `0..d`.
#[cfg(not(verify_lean))]
fn fold_convolution<B: FiniteField>(
    convolution: &mut [B],
    m: usize,
    neg_modulus: &[B],
    product: &mut B,
) {
    let d = neg_modulus.len();
    // t^s = t^(s-d) · t^d with t^d = -Σ f_i t^i, from the top degree down.
    for s in (d..2 * d - 1).rev() {
        let (low, high) = convolution.split_at_mut(s * m);
        let top = &high[..m];
        for (i, factor) in neg_modulus.iter().enumerate() {
            let start = (s - d + i) * m;
            scaled_add_assign(&mut low[start..start + m], factor, top, product);
        }
    }
}

/// The [`FiniteField::try_make_chain_poly_arith`] body every carrier shares.
///
/// When the shared packed-power table fits, each degree stores a row of
/// exponents. Its dot product accumulates the shifted start and the products
/// of the negated alphas in prime-coordinate lanes.
///
/// Otherwise the chain polynomials are held as coefficient panels by degree: for each
/// degree `k` and base coefficient `s`, one base vector holds coefficient `s`
/// of the $x^k$ coefficient of every `chain[j]` with `j ≥ k`; every chain
/// entry has degree at most its index. A buffer names an entry of this
/// handle that records its start, `x · chain[l - 1]` for the chain length
/// `l` of [`shift_x_last_into`](crate::field::matrix::ChainPolyArith::shift_x_last_into)
/// or the chain entry a [`push_buf`](crate::field::matrix::ChainPolyArith::push_buf)
/// stored, and its own $\alpha_j$; any number of buffers stay open at once.
/// The polynomial `start − Σ α_j chain[j]` is formed when the buffer is
/// pushed or finished. Its $x^k$ coefficient takes
/// $\sum_{s,u} t^{s+u} \langle \alpha_u, C_{k,s} \rangle$ over the
/// coefficient panels $\alpha_u$ of the recorded $\alpha$, `d²` base dot
/// products with delayed reduction, then the modulus fold. Until the first
/// nonzero $\alpha_j$ or the `zero` of
/// [`finish_buf`](crate::field::matrix::ChainPolyArith::finish_buf) supplies
/// an element of the field, every chain polynomial is a monomial and no
/// panel is allocated. A restarted buffer releases its entry; a dropped one
/// keeps it until the handle drops. Declines (`None`) for `n == 0`.
///
/// # Panics
///
/// `sub_scaled_into` panics when `alpha` belongs to another field than the
/// earlier nonzero $\alpha$, as the field arithmetic of `FieldPoly` does.
///
/// # Complexity
///
/// The table route takes at most `L(L+1)/2` packed products per step and
/// stores `L+1` exponents per push. The panel route takes $d^2 L(L+1)/2$ base multiply-adds in
/// `d² L` dot products, $O(d^2 L)$ base operations for the gather and fold,
/// and `O(L)` carrier constructions; pushing its result stores $d(L+1)$
/// base elements.
#[cfg(not(verify_lean))]
pub(crate) fn make_chain_poly_arith<'a, F: PanelCarrier + 'a>(
    choice: Routes,
    n: usize,
) -> Option<Box<dyn crate::field::matrix::ChainPolyArith<F> + 'a>> {
    if n == 0 {
        return None;
    }
    Some(Box::new(PanelChainPolys::<F> {
        table_budget: choice.table_budget,
        n,
        len: 0,
        panels: None,
        monomials: Vec::new(),
        bufs: std::cell::RefCell::new(ChainBufs { slots: Vec::new() }),
    }))
}

#[cfg(not(verify_lean))]
struct PanelChainPolys<F: PanelCarrier> {
    table_budget: usize,
    n: usize,
    len: usize,
    panels: Option<ChainPanels<F>>,
    /// The degree of each monomial `chain[j]` while `panels` is `None`.
    monomials: Vec<usize>,
    bufs: std::cell::RefCell<ChainBufs<F>>,
}

#[cfg(not(verify_lean))]
struct ChainPanels<F: PanelCarrier> {
    zero: F,
    columns: ChainColumns<F::Base>,
}

#[cfg(not(verify_lean))]
enum ChainColumns<B> {
    Powers(TableChain),
    Panels(CoefficientPanels<B>),
}

#[cfg(not(verify_lean))]
struct CoefficientPanels<B> {
    neg_modulus: Vec<B>,
    /// Row k, panel s holds base coefficient s of [x^k] chain[j], j >= k.
    by_degree: Vec<Vec<Vec<B>>>,
}

#[cfg(not(verify_lean))]
struct TableChain {
    tables: StoredTable,
    /// Row k stores the x^k coefficient of each entry j >= k.
    by_degree: Vec<Vec<u32>>,
}

#[cfg(not(verify_lean))]
impl TableChain {
    /// `codec` belongs to the element kept beside the chain.
    fn polynomial<F: FiniteField>(
        &self,
        buf: &ChainBuf<F>,
        codec: &impl PowerCoordinates<F>,
    ) -> Vec<u32> {
        let t = self.tables.table(codec.presentation());
        let (source, shift) = buf.start.source();
        let mut result = vec![t.zero_log(); self.by_degree.len() + 1];
        for (k, row) in self.by_degree[..=source].iter().enumerate() {
            result[k + shift] = row[source - k];
        }
        if buf.alphas.iter().all(F::is_zero) {
            return result;
        }
        let negative: Vec<_> = buf
            .alphas
            .iter()
            .map(|a| t.negate_log(codec.log(t, a).expect(FIELD_MISMATCH)))
            .collect();
        for (k, log) in result[..negative.len()].iter_mut().enumerate() {
            let alphas = &negative[k..];
            let sum = t.dot(t.power(*log), alphas, &self.by_degree[k][..alphas.len()]);
            *log = t.log_sum(sum);
        }
        result
    }
}

#[cfg(not(verify_lean))]
impl ChainBufStart {
    fn source(self) -> (usize, usize) {
        match self {
            Self::Shifted(l) => (l - 1, 1),
            Self::Entry(j) => (j, 0),
        }
    }
}

#[cfg(not(verify_lean))]
#[derive(Clone, Copy)]
enum ChainBufStart {
    /// `x · chain[l - 1]` at chain length `l`.
    Shifted(usize),
    /// `chain[j]`.
    Entry(usize),
}

#[cfg(not(verify_lean))]
struct ChainBuf<F> {
    start: ChainBufStart,
    /// $\alpha_j$ for `j < alphas.len()`, zero beyond.
    alphas: Vec<F>,
}

/// The open buffers, indexed by id. Ids count up from zero and are never
/// reused, and a pushed buffer stays open, so a charpoly block of chain
/// length `n` holds up to `n` buffers: a direct index keeps every lookup O(1).
#[cfg(not(verify_lean))]
struct ChainBufs<F> {
    slots: Vec<Option<ChainBuf<F>>>,
}

#[cfg(not(verify_lean))]
const UNSTARTED: &str = "ChainPolyArith: buffer was not started by shift_x_last_into";

#[cfg(not(verify_lean))]
fn chain_buf_id(buf: &[u8]) -> u64 {
    u64::from_le_bytes(buf.try_into().expect(UNSTARTED))
}

#[cfg(not(verify_lean))]
impl<F> ChainBufs<F> {
    fn start(&mut self, buf: ChainBuf<F>) -> u64 {
        self.slots.push(Some(buf));
        (self.slots.len() - 1) as u64
    }

    fn get(&self, id: u64) -> &ChainBuf<F> {
        self.slots
            .get(id as usize)
            .and_then(Option::as_ref)
            .expect(UNSTARTED)
    }

    fn get_mut(&mut self, id: u64) -> &mut ChainBuf<F> {
        self.slots
            .get_mut(id as usize)
            .and_then(Option::as_mut)
            .expect(UNSTARTED)
    }

    fn release(&mut self, id: u64) {
        if let Some(slot) = self.slots.get_mut(id as usize) {
            *slot = None;
        }
    }
}

#[cfg(not(verify_lean))]
impl<F: PanelCarrier> PanelChainPolys<F> {
    /// Allocates the panels from `sample`'s field, writing the monomials.
    fn materialize(&mut self, sample: &F) {
        if self.panels.is_some() {
            return;
        }
        let zero = sample.zero_like();
        if let Some((zero_log, tables)) = coordinates(&zero).and_then(|codec| {
            with_coordinates!(codec, |c| c
                .tables(self.table_budget)
                .map(|t| (t.zero_log(), t.stored())))
        }) {
            let by_degree = (0..self.len)
                .map(|k| {
                    self.monomials[k..]
                        .iter()
                        .map(|&deg| if deg == k { 0 } else { zero_log })
                        .collect()
                })
                .collect();
            self.panels = Some(ChainPanels {
                zero,
                columns: ChainColumns::Powers(TableChain { tables, by_degree }),
            });
            return;
        }
        let d = zero.relative_degree();
        let base_zero = zero.coefficient(0).zero_like();
        let base_one = base_zero.one_like();
        let by_degree = (0..self.len)
            .map(|k| {
                (0..d)
                    .map(|s| {
                        (k..self.len)
                            .map(|j| {
                                if s == 0 && self.monomials[j] == k {
                                    base_one.clone()
                                } else {
                                    base_zero.clone()
                                }
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        self.panels = Some(ChainPanels {
            columns: ChainColumns::Panels(CoefficientPanels {
                neg_modulus: (0..d).map(|i| -zero.modulus_coefficient(i)).collect(),
                by_degree,
            }),
            zero,
        });
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> CoefficientPanels<B> {
    fn polynomial<F: PanelCarrier<Base = B>>(&self, buf: &ChainBuf<F>, zero: &F) -> Vec<F> {
        let Self {
            neg_modulus,
            by_degree,
        } = self;
        let mut out = vec![zero.clone(); by_degree.len() + 1];
        let d = neg_modulus.len();
        let base_zero = zero.coefficient(0).zero_like();
        let mut cell = Vec::with_capacity(d);
        let (source, shift) = buf.start.source();
        for k in 0..=source {
            cell.clear();
            cell.extend((0..d).map(|s| by_degree[k][s][source - k].clone()));
            out[k + shift] = F::from_coefficients_unchecked(zero, &cell);
        }
        if buf.alphas.iter().all(F::is_zero) {
            return out;
        }
        let terms = buf.alphas.len();
        let alpha: Vec<Vec<F::Base>> = (0..d)
            .map(|u| {
                buf.alphas
                    .iter()
                    .map(|a| a.coefficient(u).clone())
                    .collect()
            })
            .collect();
        // Packing each alpha once and each column once per call replaces
        // the fresh scratch `dot_product_slices` fills for every product.
        let mut alpha_packed: Vec<Vec<u16>> = vec![Vec::new(); d];
        let packed = alpha
            .iter()
            .zip(&mut alpha_packed)
            .all(|(a, p)| B::try_pack_fp_medium_u16(a, p).is_some());
        let mut column_u16 = Vec::new();
        let mut convolution = vec![base_zero.clone(); 2 * d - 1];
        let mut product = base_zero.clone();
        for (k, slot) in out[..terms].iter_mut().enumerate() {
            for sum in &mut convolution {
                sum.clone_from(&base_zero);
            }
            for (s, column) in by_degree[k].iter().enumerate() {
                let column = &column[..terms - k];
                let column_packed =
                    packed && B::try_pack_fp_medium_u16(column, &mut column_u16).is_some();
                for (u, alpha_u) in alpha.iter().enumerate() {
                    let dot = column_packed
                        .then(|| B::try_fp_simd_dot_packed_u16(&alpha_packed[u][k..], &column_u16))
                        .flatten();
                    convolution[s + u] += &dot.unwrap_or_else(|| {
                        crate::field::vec::dot_product_slices(&alpha_u[k..], column, &base_zero)
                    });
                }
            }
            fold_convolution(&mut convolution, 1, neg_modulus, &mut product);
            let subtrahend = F::from_coefficients_unchecked(zero, &convolution[..d]);
            *slot = slot.clone() - subtrahend;
        }
        out
    }
}

#[cfg(not(verify_lean))]
impl<F: PanelCarrier> crate::field::matrix::ChainPolyArith<F> for PanelChainPolys<F> {
    fn push_one(&mut self) {
        assert_eq!(self.len, 0, "push_one: the chain is not empty");
        self.monomials = vec![0];
        self.len = 1;
    }

    fn shift_x_last_into(&self, buf: &mut Vec<u8>) {
        assert!(self.len > 0, "shift_x_last_into: empty chain");
        let bufs = &mut *self.bufs.borrow_mut();
        if let Ok(previous) = <[u8; 8]>::try_from(buf.as_slice()) {
            bufs.release(u64::from_le_bytes(previous));
        }
        let id = bufs.start(ChainBuf {
            start: ChainBufStart::Shifted(self.len),
            alphas: Vec::new(),
        });
        buf.clear();
        buf.extend_from_slice(&id.to_le_bytes());
    }

    fn sub_scaled_into(&mut self, buf: &mut Vec<u8>, alpha: &F, j: usize) {
        assert!(
            j < self.len,
            "sub_scaled_into: chain index {j} >= {}",
            self.len
        );
        if let Some(panels) = self.panels.as_ref() {
            panels.zero.assert_same_field(alpha);
        }
        let id = chain_buf_id(buf);
        if alpha.is_zero() {
            return;
        }
        self.materialize(alpha);
        let entry = self.bufs.get_mut().get_mut(id);
        if entry.alphas.len() <= j {
            entry.alphas.resize(self.len, alpha.zero_like());
        }
        entry.alphas[j] += alpha;
    }

    fn push_buf(&mut self, buf: &[u8]) {
        let l = self.len;
        assert!(
            l < self.n,
            "push_buf: the chain already holds {l} polynomials"
        );
        let id = chain_buf_id(buf);
        {
            let bufs = self.bufs.borrow();
            let buf = bufs.get(id);
            match self.panels.as_mut() {
                Some(ChainPanels {
                    zero,
                    columns: ChainColumns::Powers(chain),
                }) => {
                    let choice = coordinates(zero).expect("table has coordinates");
                    let next = with_coordinates!(choice, |codec| chain.polynomial(buf, &codec));
                    chain.by_degree.push(Vec::new());
                    for (row, log) in chain.by_degree.iter_mut().zip(next) {
                        row.push(log);
                    }
                }
                Some(ChainPanels {
                    zero,
                    columns: ChainColumns::Panels(panels),
                }) => {
                    let next = panels.polynomial(buf, zero);
                    panels
                        .by_degree
                        .push(vec![Vec::new(); panels.neg_modulus.len()]);
                    for (row, coefficient) in panels.by_degree.iter_mut().zip(next) {
                        for (s, column) in row.iter_mut().enumerate() {
                            column.push(coefficient.coefficient(s).clone());
                        }
                    }
                }
                None => {
                    let (source, shift) = buf.start.source();
                    self.monomials.push(self.monomials[source] + shift);
                }
            }
        }
        *self.bufs.get_mut().get_mut(id) = ChainBuf {
            start: ChainBufStart::Entry(l),
            alphas: Vec::new(),
        };
        self.len = l + 1;
    }

    fn finish_buf(&self, buf: &[u8], zero: &F) -> crate::field::poly::FieldPoly<F> {
        let bufs = self.bufs.borrow();
        let buf = bufs.get(chain_buf_id(buf));
        let coefficients = match &self.panels {
            Some(ChainPanels {
                zero,
                columns: ChainColumns::Powers(chain),
            }) => {
                let choice = coordinates(zero).expect("table has coordinates");
                with_coordinates!(choice, |codec| {
                    let t = chain.tables.table(codec.presentation());
                    chain
                        .polynomial(buf, &codec)
                        .into_iter()
                        .map(|log| codec.element(t, t.power(log), t.lanes))
                        .collect()
                })
            }
            Some(ChainPanels {
                zero,
                columns: ChainColumns::Panels(panels),
            }) => panels.polynomial(buf, zero),
            None => {
                let (source, shift) = buf.start.source();
                let mut coefficients = vec![zero.clone(); self.len + 1];
                coefficients[self.monomials[source] + shift] = zero.one_like();
                coefficients
            }
        };
        crate::field::poly::FieldPoly::new(coefficients)
    }

    fn alloc_buf(&self, max_deg: usize) -> Vec<u8> {
        let _ = max_deg;
        Vec::with_capacity(8)
    }

    fn len(&self) -> usize {
        self.len
    }
}

#[cfg(all(test, not(verify_lean)))]
mod tests {
    //! Refinement anchors of `Gf2Core.Proofs.PanelProduct` for the private
    //! steps `karatsuba`, `fold` and `interpolation_matrix`.

    use super::*;
    use crate::field::FieldPoly;
    use crate::gfp::Fp;
    use crate::gfpn::{ConstQuotient, ConstQuotientConfig};

    #[cfg(all(feature = "parallel", feature = "simd"))]
    mod forced_rows {
        use super::*;
        use crate::core_tuning as support;
        use crate::field::matrix::force_gemm_task_rows;
        use crate::gfp::simd_ops::fp_m31_gemm_classical_available;
        use gf2_kernels_simd::mersenne::M31_GEMM_ROWS;
        use std::num::NonZeroUsize;

        support::fresh_tuning_test!(quadratic_m31_schedule_uses_effective_row_grain, {
            const M31: u64 = (1 << 31) - 1;
            gf2_kernels_simd::contract::require(&[(
                "avx2",
                fp_m31_gemm_classical_available::<M31>(),
            )]);
            let depth = (crate::tuning::host_caches().l2 / size_of::<u32>()).max(1);
            for workers in [2, 4, 5] {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap()
                    .install(|| {
                        let rows = workers * M31_GEMM_ROWS;
                        let concurrent = |grain: Option<usize>| {
                            force_gemm_task_rows(grain.and_then(NonZeroUsize::new));
                            concurrent_kernel::<Fp<M31>>(
                                Routes::AUTOMATIC,
                                2,
                                PanelAlgorithm::Karatsuba,
                                (rows, depth, 1),
                            )
                            .is_some()
                        };
                        assert!(!concurrent(None));
                        assert!(!concurrent(Some(M31_GEMM_ROWS)));
                        assert!(concurrent(Some(rows)));
                    });
            }
        });
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn library_pool_wait_preserves_panel_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || {
                LAST_PANEL.set(Some(PanelRoute::Generic));
                LAST_PANEL_EVALUATION_PARALLEL.set(Some(false));
            },
            || {
                LAST_PANEL.set(None);
                LAST_PANEL_EVALUATION_PARALLEL.set(Some(true));
            },
            || (last_panel_observation(), last_panel_evaluation_parallel()),
        );
    }

    #[test]
    fn smaller_scratch_limit_on_reuse_evicts_only_oversized_buffers() {
        let mut slot = ThreadBuffers::<[Vec<u64>; 2]>::default();
        slot.run(
            None,
            || usize::MAX,
            |[small, large]| {
                small.resize(4, 1);
                large.resize(64, 2);
            },
        );
        let bound = slot.buffers[0].capacity() * size_of::<u64>();
        slot.run(
            Some(2),
            || bound,
            |[small, large]| {
                assert_eq!(small[0] + large[0], 3);
            },
        );
        assert_eq!(slot.buffers[0].capacity() * size_of::<u64>(), bound);
        assert_eq!(slot.buffers[1].capacity(), 0);
    }

    #[test]
    fn a_nested_loan_leaves_the_outer_buffers_alone() {
        thread_local! {
            static NESTED_LOAN: std::cell::RefCell<ThreadBuffers<[Vec<u8>; 1]>> =
                const { std::cell::RefCell::new(ThreadBuffers::new([Vec::new()])) };
        }
        with_thread_buffers(&NESTED_LOAN, |[outer]| {
            outer.push(1);
            with_thread_buffers(&NESTED_LOAN, |[inner]| {
                assert!(inner.is_empty());
                inner.push(2);
            });
            assert_eq!(*outer, [1]);
        });
        with_thread_buffers(&NESTED_LOAN, |[outer]| assert_eq!(*outer, [1]));
    }

    #[test]
    fn scratch_limit_applies_to_each_buffer_of_a_mixed_loan() {
        type Mixed = ([Vec<f64>; 2], [Vec<u32>; 2]);
        let mut slot = ThreadBuffers::<Mixed>::default();
        let fill = |([x, w], [y, z]): &mut Mixed| {
            x.resize(64, 1.0);
            w.resize(4, 1.0);
            y.resize(8, 1);
            z.resize(64, 1);
        };
        // Each kept buffer fits the bound alone; together they exceed it.
        let bound = 8 * size_of::<f64>();
        slot.run(None, || bound, fill);
        let held = |slot: &ThreadBuffers<Mixed>| {
            let (planes, sums) = &slot.buffers;
            (
                planes.each_ref().map(Vec::len),
                sums.each_ref().map(Vec::len),
            )
        };
        assert_eq!(held(&slot), ([0, 4], [8, 0]));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            slot.run(
                None,
                || unreachable!(),
                |buffers| {
                    fill(buffers);
                    panic!("unwind");
                },
            )
        }));
        assert!(unwound.is_err());
        assert_eq!(held(&slot), ([0, 4], [8, 0]));
    }

    /// $p_{62} = 2^{62} - 57$, stored in Montgomery form.
    const P62: u64 = 4_611_686_018_427_387_847;

    /// The monic modulus $t^R + \sum_{i<R} (i + 2) t^i$, reducible or not:
    /// every low coefficient is nonzero for $P > R + 1$, so no fold step is
    /// skipped.
    struct Dense<const P: u64>;

    impl<const R: usize, const P: u64> ConstQuotientConfig<R> for Dense<P> {
        type BaseField = Fp<P>;
        const MODULUS: [Fp<P>; R] = {
            let mut coefficients = [Fp::new(0); R];
            let mut i = 0;
            while i < R {
                coefficients[i] = Fp::new(i as u64 + 2);
                i += 1;
            }
            coefficients
        };
    }

    /// Whether an explicit product left packing buffers in `workspace`.
    fn holds_loan<B: FiniteField>(workspace: &PanelWorkspace<B>) -> bool {
        let loan = &workspace.loan;
        loan.serial.fields.storage.is_some()
            || !loan.concurrent.is_empty()
            || loan.compact.0.capacity() > 0
    }

    /// A foreign operand, scalar factor or destination entry stops the product,
    /// an overwritten destination entry included. The unwound call drops the
    /// loan, and the workspace serves the next product.
    #[test]
    fn a_foreign_entry_stops_the_panel_product() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        let field = |constant| {
            let modulus = [constant, 0, 1].map(Fp::<13>::new).to_vec();
            crate::gfpn::QuotientField::new(Fp::<13>::new(0), FieldPoly::new(modulus)).unwrap()
        };
        let (field, foreign) = (field(2), field(5));
        let own = |v| field.element(vec![Fp::new(v), Fp::new(v / 2)]).unwrap();
        let foreign = foreign.element(vec![Fp::new(1)]).unwrap();
        let matrix = |rows: usize, cols: usize| {
            let entries = (1..=rows * cols).map(|i| own(i as u64 % 13));
            FieldMatrix::from_row_major(rows, cols, entries.collect())
        };
        let (m, k, n) = (3, 4, 5);
        let run = |algorithm, factors: [u64; 2], place: Option<(usize, usize)>| {
            let mut operands = [matrix(m, k), matrix(k, n), matrix(m, n)];
            let [mut alpha, mut beta] = factors.map(own);
            match place {
                Some((3, _)) => alpha = foreign.clone(),
                Some((4, _)) => beta = foreign.clone(),
                Some((operand, i)) => {
                    let cells = operands[operand].as_data_mut_slice();
                    cells[i * (cells.len() - 1) / 2] = foreign.clone();
                }
                None => {}
            }
            let [a, b, mut out] = operands;
            let mut workspace = PanelWorkspace::default();
            workspace.set_algorithm(Some(algorithm));
            // The unwound product starts from a warm loan.
            let clean = |workspace: &mut PanelWorkspace<Fp<13>>| {
                let mut out = matrix(m, n);
                panel_gemm(
                    &own(3),
                    &matrix(m, k),
                    &matrix(k, n),
                    &own(4),
                    &mut out.submat_mut(.., ..),
                    workspace,
                );
                assert!(holds_loan(workspace), "{algorithm:?}");
                out
            };
            let expected = clean(&mut workspace);
            let mut out = out.submat_mut(.., ..);
            let product = || panel_gemm(&alpha, &a, &b, &beta, &mut out, &mut workspace);
            let stopped = catch_unwind(AssertUnwindSafe(product)).is_err();
            assert_eq!(holds_loan(&workspace), !stopped, "{algorithm:?} {place:?}");
            assert_eq!(clean(&mut workspace), expected, "{algorithm:?} {place:?}");
            stopped
        };
        for algorithm in [
            PanelAlgorithm::Karatsuba,
            PanelAlgorithm::EvaluationInterpolation,
        ] {
            // The scaled update and the overwriting product.
            for factors in [[3, 4], [1, 0]] {
                assert!(!run(algorithm, factors, None), "{algorithm:?} {factors:?}");
                for operand in 0..5 {
                    // First, middle and last entry.
                    for i in 0..3 {
                        assert!(
                            run(algorithm, factors, Some((operand, i))),
                            "{algorithm:?} {factors:?} {operand} {i}"
                        );
                    }
                }
            }
        }
    }

    /// An empty inner dimension reads both factors and the destination.
    #[test]
    fn a_foreign_factor_stops_the_empty_panel_product() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        let [own, foreign] = [2, 5].map(|constant| {
            let modulus = [constant, 0, 1].map(Fp::<13>::new).to_vec();
            let field = crate::gfpn::QuotientField::new(Fp::<13>::new(0), FieldPoly::new(modulus));
            let field = field.unwrap();
            move |v| field.element(vec![Fp::new(v)]).unwrap()
        });
        let run = |alpha, beta, cell| {
            let (a, b) = (
                FieldMatrix::new(3, 0, own(0)),
                FieldMatrix::new(0, 2, own(0)),
            );
            let mut out = FieldMatrix::new(3, 2, cell);
            let mut view = out.submat_mut(.., ..);
            let mut workspace = PanelWorkspace::default();
            let product = || panel_gemm(&alpha, &a, &b, &beta, &mut view, &mut workspace);
            let accepted = catch_unwind(AssertUnwindSafe(product)).is_ok();
            accepted.then_some(out)
        };
        for (x, y) in [0, 1, 5]
            .into_iter()
            .flat_map(|x| [0, 1, 5].map(|y| (x, y)))
        {
            let expected = FieldMatrix::new(3, 2, own(y * 3 % 13));
            assert_eq!(run(own(x), own(y), own(3)), Some(expected), "{x} {y}");
            for (alpha, beta, cell) in [
                (foreign(x), own(y), own(3)),
                (own(x), foreign(y), own(3)),
                (foreign(x), foreign(y), own(3)),
                (own(x), own(y), foreign(3)),
            ] {
                assert_eq!(run(alpha, beta, cell), None, "{x} {y}");
            }
        }
    }

    #[test]
    fn panel_workspace_retention_tracks_allocated_capacity() {
        #[cfg(feature = "parallel")]
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap()
            .install(check_serial_retention);
        #[cfg(not(feature = "parallel"))]
        check_serial_retention();
    }

    fn check_serial_retention() {
        type F = ConstQuotient<3, Dense<11>>;
        let value = F::new([Fp::new(1), Fp::new(2), Fp::new(3)]);
        let product = |workspace: &mut PanelWorkspace<Fp<11>>, side| {
            let a = FieldMatrix::new(side, side, value);
            let mut out = FieldMatrix::new(side, side, value.zero_like());
            workspace.set_algorithm(Some(PanelAlgorithm::EvaluationInterpolation));
            panel_gemm(
                &value.one_like(),
                &a,
                &a,
                &value.zero_like(),
                &mut out.submat_mut(.., ..),
                workspace,
            );
            out
        };
        let (local, bytes) = with_retained_panels(0, |w| (product(w, 4), w.idle_buffer_bytes()));
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
        let a = FieldMatrix::new(4, 4, value);
        let default = crate::field::matrix::gemm_with_panel_threshold(
            &a,
            &a,
            PanelThreshold::EvaluationInterpolation,
        );
        assert_eq!(local, default);
        // The ordinary product keeps its buffers outside the bounded idle list.
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
        assert_eq!(
            retained_thread_scratch_bytes(),
            bytes + size_of::<StoredPart<PanelWorkspace<Fp<11>>>>()
        );
        release_thread_scratch();
        let bytes = with_retained_panels(usize::MAX, |w| {
            assert_eq!(product(w, 4), local);
            w.idle_buffer_bytes()
        });
        let bound = retained_thread_scratch_bytes();
        with_retained_panels::<PanelWorkspace<Fp<11>>, _>(bound, |w| {
            assert_eq!(w.idle_buffer_bytes(), bytes);
            assert!(w.evaluation.is_some() || w.compact.is_some());
            crate::field::matrix::reset_fieldmatrix_new_count();
            assert_eq!(product(w, 4), local);
            // The test constructs its input and destination for every call.
            assert_eq!(crate::field::matrix::fieldmatrix_new_count(), 2);
        });
        with_retained_panels::<PanelWorkspace<Fp<11>>, _>(bound, |w| {
            assert_eq!(w.idle_buffer_bytes(), bytes);
            // A re-entrant borrower must get its own empty workspace.
            with_retained_panels::<PanelWorkspace<Fp<11>>, _>(bound, |inner| {
                assert!(inner.a_panels.is_empty());
                assert_eq!(product(inner, 4), local);
            });
            product(w, 16);
            assert!(w.idle_buffer_bytes() > bytes);
        });
        // The outgrown workspace is released; the re-entrant one still fits.
        assert!((1..=bound).contains(&retained_thread_scratch_bytes()));
        with_retained_panels::<PanelWorkspace<Fp<11>>, _>(bound, |w| {
            assert_eq!(w.a_panels[0].shape(), (4, 4));
        });
    }

    #[test]
    fn release_drops_spare_capacity_on_the_calling_thread() {
        let fill = |w: &mut PanelWorkspace<Fp<7>>| {
            w.cell.reserve_exact(4096);
            w.cell.push(Fp::new(1));
            w.idle_buffer_bytes()
        };
        with_retained_panels(usize::MAX, fill);
        let bytes = retained_thread_scratch_bytes();
        assert!(bytes >= size_of::<PanelWorkspace<Fp<7>>>() + 4096 * size_of::<Fp<7>>());
        for bound in [0, bytes - 1, bytes] {
            with_retained_panels(bound, fill);
            RETAINED_WORKSPACE.with(|slot| assert_eq!(slot.borrow().is_some(), bound == bytes));
        }
        std::thread::spawn(release_thread_scratch).join().unwrap();
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_some()));
        release_thread_scratch();
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
    }

    #[test]
    fn elimination_and_panel_capacities_share_the_release_bound() {
        release_thread_scratch();
        type F = ConstQuotient<3, Dense<11>>;
        let input = FieldMatrix::<F>::identity(16);
        let exercise = |w: &mut ThreadWorkspace| {
            let (elim, panels, _) = w.elimination();
            elim.ple.block.copy_from_matrix(&input);
            let panel = panels.get::<PanelWorkspace<Fp<11>>>();
            panel.cell.reserve_exact(64);
            let elim_bytes = elim.idle_buffer_bytes();
            let panel_bytes = panel.idle_buffer_bytes();
            assert!(elim_bytes >= 16 * 16 * size_of::<F>());
            assert!(panel_bytes >= 64 * size_of::<Fp<11>>());
            elim_bytes + panel_bytes
        };
        let buffers = with_retained_workspace(usize::MAX, exercise);
        let bound = retained_thread_scratch_bytes();
        with_retained_workspace(bound, |w| {
            let (elim, panels, _) = w.elimination::<F>();
            assert_eq!(elim.ple.block, input);
            assert!(panels.get::<PanelWorkspace<Fp<11>>>().cell.capacity() >= 64);
            with_retained_workspace(bound, |inner| {
                let (elim, panels, _) = inner.elimination::<F>();
                assert!(elim.ple.block.is_empty());
                assert!(panels.get::<PanelWorkspace<Fp<11>>>().cell.is_empty());
            });
        });
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_some()));
        // Below the joint charge the elimination part, charged first, stays.
        with_retained_workspace(bound - 1, |w| assert_eq!(exercise(w), buffers));
        assert!((1..bound).contains(&retained_thread_scratch_bytes()));
        with_retained_workspace(bound, |w| {
            let (elim, panels, _) = w.elimination::<F>();
            assert_eq!(elim.ple.block, input);
            assert!(panels.get::<PanelWorkspace<Fp<11>>>().cell.is_empty());
        });
        with_retained_workspace(0, |w| assert_eq!(exercise(w), buffers));
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
        with_retained_workspace(bound, exercise);
        release_thread_scratch();
        RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn ordered_base_batch_leaves_worker_slots_empty() {
        use crate::field::matrix::{fieldmatrix_new_count, reset_fieldmatrix_new_count};
        // The seven evaluation products of the p62 quartic control.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .build()
            .unwrap();
        let n = 256;
        let identity = FieldMatrix::<Fp<P62>>::identity(n);
        let inputs: Vec<_> = (0..7)
            .map(|salt| random_matrix::<P62>(n, n, salt))
            .collect();
        let pairs: Vec<_> = inputs.iter().map(|a| (a, &identity)).collect();
        for omit in [false, true] {
            pool.broadcast(|_| reset_fieldmatrix_new_count());
            let outputs = pool.install(|| {
                crate::field::matrix::with_gemm_loan_mode(omit, || {
                    parallel_base_products(&pairs, false, None)
                })
            });
            assert_eq!(outputs, inputs);
            let per_worker = pool.broadcast(|_| {
                RETAINED_WORKSPACE.with(|slot| assert!(slot.borrow().is_none()));
                fieldmatrix_new_count()
            });
            // Every task allocates its output and its transpose on the same worker.
            assert!(per_worker.iter().all(|count| count % 2 == 0));
            assert_eq!(per_worker.iter().sum::<u64>(), 2 * pairs.len() as u64);
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn lent_base_batch_runs_on_its_parts() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .build()
            .unwrap();
        let n = 64;
        let identity = FieldMatrix::<Fp<251>>::identity(n);
        let inputs: Vec<_> = (0..7)
            .map(|salt| random_matrix::<251>(n, n, salt))
            .collect();
        let pairs: Vec<_> = inputs.iter().map(|a| (a, &identity)).collect();
        let unlent = || {
            pool.broadcast(|_| unlent_prime_gemm_calls())
                .iter()
                .sum::<usize>()
        };
        let mut parts: Vec<ProductParts> = (0..pairs.len()).map(|_| Default::default()).collect();
        let before = unlent();
        for _ in 0..2 {
            let outputs = pool.install(|| parallel_base_products(&pairs, false, Some(&mut parts)));
            assert_eq!(outputs, inputs);
            assert_eq!(unlent(), before);
            assert!(parts.iter().all(|parts| parts.fields.storage.is_some()));
        }
        let lone = pool.install(|| parallel_base_products(&pairs, false, None));
        assert_eq!(lone, inputs);
        assert_eq!(unlent(), before + pairs.len());
    }

    /// A held workspace lends its parts to serial base products and to each
    /// pair of a concurrent batch, in whichever pool runs the call.
    #[cfg(feature = "parallel")]
    #[test]
    fn held_workspace_lends_every_base_product() {
        type F = ConstQuotient<2, Dense<7>>;
        type Prime = Fp<7>;
        let n = 64;
        let entry = |x: usize| F::new([coordinate(x as u64), coordinate(x as u64 + 11)]);
        let a = FieldMatrix::from_row_major(n, n, (0..n * n).map(entry).collect());
        let expected =
            crate::field::matrix::gemm_with_panel_threshold(&a, &a, PanelThreshold::Generic);
        for algorithm in [
            PanelAlgorithm::Karatsuba,
            PanelAlgorithm::EvaluationInterpolation,
        ] {
            for workers in [1, 4] {
                let mut workspace = PanelWorkspace::<Prime>::new();
                workspace.set_algorithm(Some(algorithm));
                let mut held = None;
                // The second pool has cold worker stores.
                for _ in 0..2 {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(workers)
                        .build()
                        .unwrap();
                    let mut out = FieldMatrix::new(n, n, F::new([Prime::new(0); 2]));
                    let (zero, one) = (a.get(0, 0).zero_like(), a.get(0, 0).one_like());
                    pool.install(|| {
                        let mut out = out.submat_mut(.., ..);
                        panel_gemm(&one, &a, &a, &zero, &mut out, &mut workspace);
                    });
                    assert_eq!(out, expected, "{algorithm:?} on {workers} workers");
                    let stores = pool.broadcast(|_| {
                        (unlent_prime_gemm_calls(), retained_thread_scratch_bytes())
                    });
                    assert!(
                        stores.iter().all(|&store| store == (0, 0)),
                        "{algorithm:?} on {workers} workers: {stores:?}"
                    );
                    let bytes = workspace.loan.idle_bytes();
                    assert!(bytes > 0);
                    assert_eq!(*held.get_or_insert(bytes), bytes, "{algorithm:?}");
                }
                assert_eq!(
                    workspace.loan.concurrent.is_empty(),
                    workers == 1 || algorithm == PanelAlgorithm::EvaluationInterpolation,
                    "{algorithm:?} on {workers} workers"
                );
            }
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn retention_limit_follows_the_calling_pool() {
        let caches = crate::tuning::host_caches();
        let selectors = crate::tuning::CoreSelectors::CONSERVATIVE.gemm;
        let external = match caches.last_level_size() {
            0 => caches.l2,
            c => (c / rayon::current_num_threads()).max(1),
        };
        assert_eq!(selectors.panel_workspace_limit(), external);
        for width in [1, 2, 3, 6] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(width)
                .build()
                .unwrap();
            let expected = match caches.last_level_size() {
                0 => caches.l2,
                c => c / width,
            };
            assert_eq!(pool.install(|| selectors.panel_workspace_limit()), expected);
        }
    }

    // The global pool width is process-wide, so each width runs in a child.
    #[cfg(feature = "parallel")]
    #[test]
    fn external_limit_divides_the_cache_by_the_global_width() {
        const CHILD: &str = "GF2_EXTERNAL_LIMIT_WIDTH";
        let caches = crate::tuning::host_caches();
        let selectors = crate::tuning::CoreSelectors::CONSERVATIVE.gemm;
        if let Ok(width) = std::env::var(CHILD) {
            let width: usize = width.parse().unwrap();
            assert_eq!(rayon::current_num_threads(), width);
            assert!(rayon::current_thread_index().is_none());
            let expected = match caches.last_level_size() {
                0 => caches.l2,
                c => c / width,
            };
            assert_eq!(selectors.panel_workspace_limit(), expected);
            if width == 1 && caches.last_level_size() != 0 {
                assert_eq!(selectors.panel_workspace_limit(), caches.last_level_size());
            }
            return;
        }
        let executable = std::env::current_exe().unwrap();
        for width in [1, 3] {
            let output = std::process::Command::new(&executable)
                .args(["--exact", "field::panel_gemm::tests::external_limit_divides_the_cache_by_the_global_width"])
                .env(CHILD, width.to_string())
                .env("RAYON_NUM_THREADS", width.to_string())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "width {width}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }

    /// A product nested in an ordinary one starts cold, the outer one's buffers
    /// replace its own, and a panic leaves none.
    #[test]
    fn ordinary_panels_leave_the_thread_for_the_call() {
        type F = ConstQuotient<2, Dense<7>>;
        let matrix = |n: usize| {
            let cell = |x: usize| F::new([coordinate(x as u64), coordinate(x as u64 + 11)]);
            FieldMatrix::from_row_major(n, n, (0..n * n).map(cell).collect())
        };
        let product = |n: usize| {
            let a = matrix(n);
            let forced =
                |threshold| crate::field::matrix::gemm_with_panel_threshold(&a, &a, threshold);
            assert_eq!(
                forced(PanelThreshold::Karatsuba),
                forced(PanelThreshold::Generic)
            );
        };
        release_thread_scratch();
        product(33);
        let inner = retained_thread_scratch_bytes();
        assert!(inner > 0);
        // The second call settles the length of the list of idle planes.
        let settled = |n| [(); 2].iter().for_each(|()| product(n));
        settled(65);
        let outer = retained_thread_scratch_bytes();
        assert!(outer > inner);
        for unwinds in [false, true] {
            settled(65);
            let call = || {
                with_ordinary_panels::<Fp<7>, _>(ResourcePolicy::Ordinary, |workspace, loan| {
                    assert!(!workspace.a_panels.is_empty() && loan.is_some());
                    assert_eq!(retained_thread_scratch_bytes(), 0);
                    if unwinds {
                        std::panic::resume_unwind(Box::new(()));
                    }
                    product(33);
                    assert_eq!(retained_thread_scratch_bytes(), inner);
                })
            };
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).is_err();
            assert_eq!(stopped, unwinds);
            assert_eq!(
                retained_thread_scratch_bytes(),
                if unwinds { 0 } else { outer }
            );
        }
        // The next products rebuild what the unwound one dropped.
        settled(65);
        assert_eq!(retained_thread_scratch_bytes(), outer);
        release_thread_scratch();
        assert_eq!(retained_thread_scratch_bytes(), 0);
    }

    #[test]
    fn different_primes_reuse_their_own_panels() {
        type Mod3 = PanelWorkspace<Fp<3>>;
        type Mod7 = PanelWorkspace<Fp<7>>;
        with_retained_panels::<Mod3, _>(usize::MAX, |w| w.cell.push(Fp::new(2)));
        with_retained_panels::<Mod7, _>(usize::MAX, |w| w.cell.push(Fp::new(6)));
        let bound = retained_thread_scratch_bytes();
        with_retained_panels::<Mod3, _>(bound, |outer| {
            assert_eq!(outer.cell, [Fp::new(2)]);
            with_retained_panels::<Mod7, _>(bound, |inner| {
                assert_eq!(inner.cell, [Fp::new(6)]);
            });
        });
        assert_eq!(retained_thread_scratch_bytes(), bound);
    }

    /// A held workspace keeps the compact vectors of its last product, as a
    /// fresh workspace would, across extensions of one base, shapes and routes.
    #[test]
    fn held_compact_vectors_follow_the_last_product() {
        type Base = Fp<31>;
        type Shape = (usize, usize, usize);
        fn product<const D: usize>(
            workspace: &mut PanelWorkspace<Base>,
            algorithm: PanelAlgorithm,
            (m, k, n): Shape,
        ) -> [usize; 2] {
            let zero = ConstQuotient::<D, Dense<31>>::new([Base::new(0); D]);
            let matrix = |rows: usize, cols: usize, salt: usize| {
                let entry = |x: usize| {
                    ConstQuotient::new(std::array::from_fn(|i| {
                        coordinate((salt + D * x + i) as u64)
                    }))
                };
                FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect())
            };
            let (a, b) = (matrix(m, k, 3), matrix(k, n, 5));
            let mut out = FieldMatrix::new(m, n, zero.one_like());
            workspace.set_algorithm(Some(algorithm));
            let view = &mut out.submat_mut(.., ..);
            panel_gemm(&zero.one_like(), &a, &b, &zero, view, workspace);
            let expected = if k == 0 {
                FieldMatrix::new(m, n, zero)
            } else {
                crate::field::matrix::gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
            };
            assert_eq!(out, expected, "degree {D}, {algorithm:?}, {m}x{k}x{n}");
            let (bytes, sums) = &workspace.loan.compact;
            [bytes.capacity(), sums.capacity()]
        }
        type Product = fn(&mut PanelWorkspace<Base>, PanelAlgorithm, Shape) -> [usize; 2];
        let evaluation = PanelAlgorithm::EvaluationInterpolation;
        let large = (65, 63, 64);
        let steps: [(Product, PanelAlgorithm, Shape); 9] = [
            (product::<3>, evaluation, (5, 7, 3)),
            (product::<6>, evaluation, large),
            (product::<3>, evaluation, large),
            (product::<2>, evaluation, (3, 65, 7)),
            (product::<6>, PanelAlgorithm::Karatsuba, (9, 8, 7)),
            (product::<6>, evaluation, large),
            (product::<6>, evaluation, (4, 0, 6)),
            (product::<6>, evaluation, (0, 4, 6)),
            (product::<3>, evaluation, (64, 1, 65)),
        ];
        let check = || {
            let mut held = PanelWorkspace::new();
            let mut last = [0; 2];
            for (product, algorithm, shape) in steps {
                let (m, k, n) = shape;
                // An empty product returns before it reaches the workspace.
                if m * k * n > 0 {
                    last = product(&mut PanelWorkspace::new(), algorithm, shape);
                }
                assert_eq!(last == [0; 2], algorithm != evaluation, "{shape:?}");
                for _ in 0..2 {
                    assert_eq!(product(&mut held, algorithm, shape), last, "{shape:?}");
                }
            }
        };
        #[cfg(feature = "parallel")]
        for workers in [1, 4] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(check);
        }
        #[cfg(not(feature = "parallel"))]
        check();
    }

    /// `p - 1` for every seed divisible by 7, uniform otherwise.
    fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
        if seed.is_multiple_of(7) {
            Fp::new(P - 1)
        } else {
            Fp::new(crate::rng::splitmix64(&mut { seed }) % P)
        }
    }

    fn random_matrix<const P: u64>(rows: usize, cols: usize, salt: u64) -> FieldMatrix<Fp<P>> {
        let mut out = FieldMatrix::new(rows, cols, Fp::new(0));
        for r in 0..rows {
            for c in 0..cols {
                out.set(
                    r,
                    c,
                    coordinate(salt.wrapping_mul(1009) + (r * cols + c) as u64),
                );
            }
        }
        out
    }

    fn naive_product<const P: u64>(
        x: &FieldMatrix<Fp<P>>,
        y: &FieldMatrix<Fp<P>>,
    ) -> FieldMatrix<Fp<P>> {
        let mut out = FieldMatrix::new(x.rows(), y.cols(), Fp::new(0));
        for i in 0..x.rows() {
            for j in 0..y.cols() {
                let mut cell = Fp::new(0);
                for l in 0..x.cols() {
                    cell += x.get(i, l) * y.get(l, j);
                }
                out.set(i, j, cell);
            }
        }
        out
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn evaluation_parallelism_tracks_private_l2_and_override() {
        type Base = Fp<P62>;
        let template = ConstQuotient::<4, Dense<P62>>::new([Base::new(0); 4]);
        let algorithm = PanelAlgorithm::EvaluationInterpolation;
        let l2 = 8 * std::mem::size_of::<Base>();
        for workers in [1, 3] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap();
            let unlent = || {
                pool.broadcast(|_| unlent_prime_gemm_calls())
                    .iter()
                    .sum::<usize>()
            };
            let before = unlent();
            pool.install(|| {
                for (shape, minimum, enough_bytes) in [
                    ((3, 2, 3), None, false),
                    ((4, 2, 3), None, true),
                    ((3, 2, 4), None, true),
                    ((5, 2, 3), None, true),
                    ((3, 2, 5), None, true),
                    ((3, 2, 3), Some(1), true),
                    ((5, 2, 3), Some(usize::MAX), false),
                ] {
                    let (m, k, n) = shape;
                    let choice = minimum.map_or(Routes::AUTOMATIC, |v| {
                        Routes::AUTOMATIC.with_panel_schedule(
                            crate::reference::PanelSchedule::AUTOMATIC.with_min_transform_bytes(
                                crate::reference::Extent::Exactly(
                                    std::num::NonZeroUsize::new(v).unwrap(),
                                ),
                            ),
                        )
                    });
                    let batch = concurrent_kernel::<Base>(choice, 4, algorithm, shape);
                    assert_eq!(batch.is_some(), workers > 1);
                    // The gate compact evaluation shares.
                    assert_eq!(
                        pooled_evaluation::<Base>(choice, shape, || l2),
                        enough_bytes
                    );
                    let mut workspace = PanelWorkspace::new();
                    workspace.a_panels = (0..4).map(|i| random_matrix(m, k, i)).collect();
                    workspace.b_panels = (4..8).map(|i| random_matrix(k, n, i)).collect();
                    let mut products = 0;
                    evaluation_product(
                        choice,
                        &template,
                        (&mut workspace, Some(&mut BaseLoan::default())),
                        &mut products,
                        true,
                        batch.map(|batch| batch.multiply),
                        || l2,
                    );
                    assert_eq!(products, 7);
                    assert_eq!(
                        last_panel_evaluation_parallel(),
                        Some(workers > 1 && enough_bytes),
                        "{workers} workers, shape {shape:?}, override {minimum:?}"
                    );
                }
            });
            // Every route ran its products on the lent parts.
            assert_eq!(unlent(), before, "{workers} workers");
        }
    }

    fn check_karatsuba<const P: u64>(
        d: usize,
        (m, k, n): (usize, usize, usize),
        salt: u64,
        batch: Option<&ConcurrentProducts<Fp<P>>>,
    ) {
        let zero = Fp::<P>::new(0);
        let a: Vec<_> = (0..d)
            .map(|s| random_matrix::<P>(m, k, salt + s as u64))
            .collect();
        let b: Vec<_> = (0..d)
            .map(|t| random_matrix::<P>(k, n, salt + 100 + t as u64))
            .collect();
        let mut products = 0;
        let mut coefficients = Vec::new();
        karatsuba(
            Routes::AUTOMATIC,
            (&a, &b),
            &mut products,
            false,
            batch,
            (&mut PanelBuffers::default(), Some(&mut BaseLoan::default())),
            &mut coefficients,
        );
        assert_eq!(products, base_product_count(d), "d = {d}");
        assert_eq!(coefficients.len(), 2 * d - 1, "d = {d}");
        for (h, coefficient) in coefficients.iter().enumerate() {
            let mut schoolbook = FieldMatrix::new(m, n, zero);
            for (s, a_s) in a.iter().enumerate() {
                for (t, b_t) in b.iter().enumerate() {
                    if s + t == h {
                        schoolbook += &naive_product(a_s, b_t);
                    }
                }
            }
            assert_eq!(coefficient, &schoolbook, "d = {d}, h = {h}");
        }
    }

    /// L-K1, L-K2, L-K3: the `2d - 1` matrices of `karatsuba` are
    /// $\sum_{s+t=h} A_s B_t$, through the explicit arms `d = 2, 3` and the
    /// recursive split at `d = 4` (equal halves) and `d = 5` (a shorter high
    /// half, whose missing terms read as zero).
    #[test]
    fn karatsuba_matches_schoolbook_convolution() {
        for d in 1..=5 {
            for shape in [(1, 1, 1), (2, 3, 4), (3, 1, 2)] {
                check_karatsuba::<P62>(d, shape, 7 * d as u64, None);
                check_karatsuba::<11>(d, shape, 13 * d as u64, None);
            }
        }
    }

    #[test]
    fn terminal_karatsuba_batches_are_bounded_and_ordered() {
        use std::sync::Mutex;
        type Base = Fp<11>;
        static WIDTHS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

        fn record(
            _: Routes,
            products: &mut [PanelProduct<'_, Base>],
            record_observations: bool,
            _: Option<&mut [ProductParts]>,
        ) -> Vec<FieldMatrix<Base>> {
            assert!(!record_observations);
            WIDTHS.lock().unwrap().push(products.len());
            products
                .iter()
                .map(|p| naive_product(&p.left, &p.right))
                .collect()
        }

        let check = || {
            let shape = (2, 3, 4);
            for (degree, cap, minimum, widths) in [
                (5, None, 2, &[6, 3, 6][..]),
                (5, Some(1), 2, &[]),
                (5, Some(2), 2, &[2, 2, 2, 2, 1, 2, 2, 2]),
                (5, Some(3), 2, &[3, 3, 3, 3, 3]),
                (5, Some(4), 2, &[4, 2, 3, 4, 2]),
                (5, Some(5), 2, &[5, 1, 3, 5, 1]),
                (5, Some(6), 2, &[6, 3, 6]),
                (5, Some(4), 4, &[4, 2, 4, 2]),
                (4, None, 2, &[3, 3, 3]),
                (4, Some(4), 4, &[]),
            ] {
                #[cfg(feature = "parallel")]
                let batch = {
                    use crate::reference::{Extent, PanelBatchCap, PanelSchedule};
                    use std::num::NonZeroUsize;

                    let choice = Routes::AUTOMATIC.with_panel_batch_cap(
                        cap.and_then(NonZeroUsize::new)
                            .map_or(PanelBatchCap::Automatic, PanelBatchCap::AtMost),
                    );
                    let choice = choice.with_panel_schedule(
                        PanelSchedule::AUTOMATIC
                            .with_min_products(Extent::Exactly(NonZeroUsize::new(minimum).unwrap()))
                            .with_recursive_grain(Extent::Exactly(NonZeroUsize::MIN)),
                    );
                    concurrent_kernel::<Base>(choice, degree, PanelAlgorithm::Karatsuba, shape).map(
                        |batch| ConcurrentProducts {
                            multiply: record,
                            ..batch
                        },
                    )
                };
                #[cfg(not(feature = "parallel"))]
                let batch = Some(ConcurrentProducts {
                    multiply: record,
                    limit: cap.unwrap_or(6),
                    minimum,
                });
                check_karatsuba(degree, shape, 41, batch.as_ref());
                assert_eq!(
                    std::mem::take(&mut *WIDTHS.lock().unwrap()),
                    widths,
                    "degree {degree}, cap {cap:?}, minimum {minimum}",
                );
            }
        };
        #[cfg(feature = "parallel")]
        rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .build()
            .unwrap()
            .install(check);
        #[cfg(not(feature = "parallel"))]
        check();
    }

    fn modulus_polynomial<const R: usize, const P: u64>() -> FieldPoly<Fp<P>> {
        let template = ConstQuotient::<R, Dense<P>>::new([Fp::new(0); R]);
        let mut coefficients: Vec<_> = (0..R).map(|i| template.modulus_coefficient(i)).collect();
        coefficients.push(Fp::new(1));
        FieldPoly::new(coefficients)
    }

    fn folded<const R: usize, const P: u64>(
        coefficients: &[FieldMatrix<Fp<P>>],
    ) -> Vec<FieldMatrix<Fp<P>>> {
        let template = ConstQuotient::<R, Dense<P>>::new([Fp::new(0); R]);
        let mut out = coefficients.to_vec();
        fold(&template, R, &mut out, &Fp::new(0), &mut Vec::new());
        out.truncate(R);
        out
    }

    fn check_fold<const R: usize, const P: u64>(salt: u64) {
        let (rows, cols) = (2, 3);
        let zero = Fp::<P>::new(0);
        let modulus = modulus_polynomial::<R, P>();
        let input = |salt: u64| -> Vec<_> {
            (0..2 * R - 1)
                .map(|h| random_matrix::<P>(rows, cols, salt + h as u64))
                .collect()
        };
        let x = input(salt);
        let y = input(salt + 50);
        let fx = folded::<R, P>(&x);
        // L-F1: entrywise, the fold is the remainder by the monic modulus.
        for r in 0..rows {
            for c in 0..cols {
                let entry = FieldPoly::new(x.iter().map(|m| m.get(r, c)).collect());
                let (_, remainder) = entry.div_rem(&modulus);
                for (i, coefficient) in fx.iter().enumerate() {
                    assert_eq!(
                        coefficient.get(r, c),
                        remainder.coeff_or_zero(i, &zero),
                        "R = {R}, entry ({r}, {c}), coefficient {i}"
                    );
                }
            }
        }
        // L-F2: the fold of a linear combination is the combination of the folds.
        let (u, v) = (coordinate::<P>(salt + 1), coordinate::<P>(salt + 2));
        let combined: Vec<_> = x
            .iter()
            .zip(&y)
            .map(|(p, q)| {
                let mut out = FieldMatrix::new(rows, cols, zero);
                for r in 0..rows {
                    for c in 0..cols {
                        out.set(r, c, u * p.get(r, c) + v * q.get(r, c));
                    }
                }
                out
            })
            .collect();
        let fy = folded::<R, P>(&y);
        for (i, coefficient) in folded::<R, P>(&combined).iter().enumerate() {
            for r in 0..rows {
                for c in 0..cols {
                    assert_eq!(
                        coefficient.get(r, c),
                        u * fx[i].get(r, c) + v * fy[i].get(r, c),
                        "R = {R}, entry ({r}, {c}), coefficient {i}"
                    );
                }
            }
        }
    }

    /// L-F1, L-F2: `fold` of `2d - 1` coefficient matrices leaves, entrywise,
    /// the remainder by the monic modulus from `FieldPoly::div_rem`, and is
    /// linear in its input.
    #[test]
    fn fold_matches_reference_reduction() {
        check_fold::<1, P62>(1);
        check_fold::<2, P62>(2);
        check_fold::<3, P62>(3);
        check_fold::<4, P62>(4);
        check_fold::<5, P62>(5);
        check_fold::<2, 11>(6);
        check_fold::<3, 11>(7);
        check_fold::<5, 11>(8);
    }

    fn check_interpolation<const R: usize, const P: u64>(salt: u64) {
        let d = R;
        let q = 2 * d - 2;
        let zero = Fp::<P>::new(0);
        let template = ConstQuotient::<R, Dense<P>>::new([Fp::new(0); R]);
        let plan = EvaluationPlan::new(&template);
        let points: Vec<_> = (0..q).map(|j| Fp::<P>::new(j as u64)).collect();
        let modulus = modulus_polynomial::<R, P>();
        let unfolded = interpolation_matrix(&points, &zero);
        for trial in 0..4 {
            let a: Vec<_> = (0..d)
                .map(|s| coordinate::<P>(salt + 10 * trial + s as u64))
                .collect();
            let b: Vec<_> = (0..d)
                .map(|t| coordinate::<P>(salt + 10 * trial + 5 + t as u64))
                .collect();
            // The point products: a(x_j) b(x_j) at x_j = j, then a_{d-1} b_{d-1}.
            let horner = |c: &[Fp<P>], x: Fp<P>| c.iter().rev().fold(zero, |acc, y| acc * x + *y);
            let mut values: Vec<_> = points
                .iter()
                .map(|&x| horner(&a, x) * horner(&b, x))
                .collect();
            values.push(a[d - 1] * b[d - 1]);
            for (row, value) in plan.evaluation.iter().zip(&values) {
                let ev = |c: &[Fp<P>]| row.iter().zip(c).fold(zero, |acc, (w, y)| acc + *w * *y);
                assert_eq!(ev(&a) * ev(&b), *value, "R = {R}: evaluation row");
            }
            let product = FieldPoly::new(a.clone()).mul(&FieldPoly::new(b.clone()));
            // L-E2: the unfolded matrix gives the 2d - 1 unreduced coefficients.
            for (h, row) in unfolded.iter().enumerate() {
                let coefficient = row
                    .iter()
                    .zip(&values)
                    .fold(zero, |acc, (w, y)| acc + *w * *y);
                assert_eq!(
                    coefficient,
                    product.coeff_or_zero(h, &zero),
                    "R = {R}: unreduced coefficient {h}"
                );
            }
            // L-E2 with L-F1, L-F2: the cached folded matrix gives the reduced ones.
            let (_, reduced) = product.div_rem(&modulus);
            for i in 0..d {
                let coefficient = (0..=q).fold(zero, |acc, j| {
                    acc + plan.recombination.get(i, j) * values[j]
                });
                assert_eq!(
                    coefficient,
                    reduced.coeff_or_zero(i, &zero),
                    "R = {R}: reduced coefficient {i}"
                );
            }
        }
    }

    /// L-E2 and its composition with the fold: for the `2d - 2` finite points
    /// `0, 1, …` and infinity, the interpolation matrix `EvaluationPlan::new`
    /// builds before its fold maps the point products of random `a`, `b` of
    /// degree below `d` to the coefficients of `a b`, and the cached folded
    /// matrix maps them to `a b` reduced by the modulus.
    #[test]
    fn evaluation_plan_satisfies_interpolation_identity() {
        check_interpolation::<1, 11>(1);
        check_interpolation::<2, 11>(2);
        check_interpolation::<3, 11>(3);
        check_interpolation::<4, 11>(4);
        check_interpolation::<5, 11>(5);
        check_interpolation::<2, P62>(6);
        check_interpolation::<4, P62>(7);
        check_interpolation::<5, P62>(8);
    }

    /// `PanelBuffers::take` hands out a free buffer of another shape when none
    /// matches; its stale cells and shape must not reach the result.
    #[test]
    fn reused_buffers_of_another_shape_match_fresh_ones() {
        const SIDES: [usize; 5] = [0, 1, 63, 64, 65];
        let matrix = |rows: usize, cols: usize, seed: u64| {
            let mut m = FieldMatrix::new(rows, cols, Fp::<11>::new(0));
            for i in 0..rows {
                for j in 0..cols {
                    m.set(i, j, Fp::new(seed + 3 * i as u64 + 5 * j as u64));
                }
            }
            m
        };
        for (t, &m) in SIDES.iter().enumerate() {
            let (k, n) = (SIDES[(t + 1) % 5], SIDES[(t + 2) % 5]);
            let (x, y, z) = (matrix(m, k, 1), matrix(k, n, 2), matrix(m, k, 4));
            let mut fresh = PanelBuffers::default();
            let product = fresh.product(
                Routes::AUTOMATIC,
                &x,
                &y,
                false,
                Some(&mut BaseLoan::default()),
            );
            let sum = fresh.sum(&x, Some(&z));
            assert_eq!(product, crate::field::matrix::gemm(&x, &y));
            let mut parts = BaseLoan::default();
            for &rows in &SIDES {
                for &cols in &SIDES {
                    let donor = || matrix(rows, cols, 7);
                    let mut reused = PanelBuffers::<Fp<11>>::default();
                    reused.free.push(donor());
                    assert_eq!(
                        reused.product(Routes::AUTOMATIC, &x, &y, false, Some(&mut parts)),
                        product,
                        "{rows}x{cols}"
                    );
                    reused.free.push(donor());
                    assert_eq!(reused.sum(&x, Some(&z)), sum, "{rows}x{cols}");
                }
            }
        }
    }

    #[test]
    fn operand_sums_match_scalar_addition() {
        use crate::gf2m::{Gf256, Gf2mField, Poly11b};

        fn check<F: FiniteField>(element: impl Fn(usize) -> F) {
            let past_l1 = crate::tuning::host_caches().l1d / size_of::<F>() + 1;
            let matrix = |len: usize, seed: usize| {
                FieldMatrix::from_row_major(
                    1,
                    len,
                    (0..len)
                        .map(|i| element(i * (2 * seed + 1) + seed))
                        .collect(),
                )
            };
            for len in [0, 1, 63, 64, 65, past_l1] {
                let (x, y) = (matrix(len, 0), matrix(len, 1));
                let mut expected = x.clone();
                for (cell, rhs) in expected
                    .as_data_mut_slice()
                    .iter_mut()
                    .zip(y.as_data_slice())
                {
                    *cell += rhs;
                }
                for (rhs, expected) in [(None, &x), (Some(&y), &expected)] {
                    let mut buffers = PanelBuffers::default();
                    assert_eq!(&buffers.sum(&x, rhs), expected, "fresh, length {len}");
                    for donor_len in [len, len / 2, len + 1] {
                        buffers.free.push(matrix(donor_len, 2));
                        assert_eq!(
                            &buffers.sum(&x, rhs),
                            expected,
                            "length {len}, donor length {donor_len}"
                        );
                    }
                }
            }
        }

        check(|i| Fp::<7>::new(i as u64));
        check(|i| Fp::<251>::new(i as u64));
        check(|i| Fp::<{ (1 << 31) - 1 }>::new((i as u64).wrapping_mul(0x9e37_79b9)));
        check(|i| Fp::<2>::new((i ^ (i >> 1)) as u64));
        check(|i| Gf256::<Poly11b>::new(i as u8));
        let binary = Gf2mField::new(8, 0x11b);
        check(|i| binary.element(u64::from(i as u8)));
    }

    #[cfg(not(verify_lean))]
    #[test]
    fn lone_product_while_the_store_is_borrowed_allocates_its_own() {
        use crate::field::matrix::gemm;
        for n in [0usize, 1, 63, 64, 65] {
            let mut a = FieldMatrix::new(n, n, Fp::<251>::new(0));
            for i in 0..n {
                for j in 0..n {
                    a.set(i, j, Fp::<251>::new((i * 7 + j * 3 + 1) as u64));
                }
            }
            let expected = gemm(&a, &a);
            assert_eq!(
                with_prime_gemm_scratch_borrowed(|| gemm(&a, &a)),
                expected,
                "order {n}"
            );
        }
    }
}

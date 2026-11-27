//! Extension-field matrix product through base-field products.
//!
//! An `m × k` matrix $A$ over an extension carrier of relative degree $d$
//! splits into coefficient panels $A = \sum_{i<d} A_i t^i$ over the
//! carrier's immediate base field, and likewise $B = \sum_{j<d} B_j t^j$.
//! [`panel_gemm`] forms the $2d - 1$ coefficient matrices of
//! $\sum_{i,j} A_i B_j t^{i+j}$ from $K(d)$ base products by Karatsuba, with
//! $K(1) = 1$, $K(2) = 3$, $K(3) = 6$ and
//! $K(d) = 2K(\lceil d/2 \rceil) + K(\lfloor d/2 \rfloor)$ for $d \ge 4$
//! (see [`base_product_count`]), folds them by the monic modulus, and writes
//! $C \gets \alpha AB + \beta C$. Each base product is
//! [`crate::field::matrix::gemm`] over the base field, so a tower recurses
//! and the prime-field kernels run at the bottom; a carrier of relative
//! degree 1 runs one base product.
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
use crate::field::matrix::{
    gemm, gemm_tiled_with, FieldMatrix, MatViewMut, QuietObservations, GEMM_COL_TILE, GEMM_ROW_TILE,
};
#[cfg(not(verify_lean))]
use crate::field::vec::FieldVec;
#[cfg(not(verify_lean))]
use crate::field::FiniteField;
#[cfg(not(verify_lean))]
use crate::matrix_like::MatrixLike;

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Whole-product dispatch information returned by [`crate::field::FiniteField::gemm_capability`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GemmCapability {
    /// Opt into contiguous classical products and blocked solves.
    pub classical: bool,
    /// Offer coefficient panels before allocating extension-element scratch.
    pub panels: bool,
    /// Carrier elements per vector of the owned product's kernel, the output
    /// cells of one register block for a register-blocked scalar kernel, or
    /// 1 for per-cell scalar work. Panel carriers report 1: their vectors act on base-field
    /// coefficients, whose own capability supplies the panel threshold.
    pub lane_width: usize,
}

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
        /// The number of base-field products, [`base_product_count`]`(d)`.
        base_products: usize,
    },
}

/// The number $K(d)$ of base products [`panel_gemm`] spends on relative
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
    let elements = crate::tuning::host_caches().l1d / std::mem::size_of::<B>().max(1);
    (B::gemm_capability(m, k, n).lane_width.max(1) * elements.max(1)).div_ceil((d * d).max(1))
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
    panel_route_with_policy(sample, m, k, n, threshold, false)
}

/// Reports the panel route available to a fused view update for `sample` and
/// shape `m × k` by `k × n`. Under `Structural`, it admits panels only when
/// the immediate base has a whole-product kernel (`lane_width > 1` or `panels`),
/// since that kernel amortises gather, Karatsuba recombination and fold costs;
/// `MinVolume` and `Generic` remain caller overrides.
#[must_use]
#[cfg(not(verify_lean))]
pub fn fused_panel_route<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
) -> PanelRoute {
    panel_route_with_policy(sample, m, k, n, threshold, true)
}

#[cfg(not(verify_lean))]
fn panel_route_with_policy<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
    fused: bool,
) -> PanelRoute {
    if m == 0 || k == 0 || n == 0 {
        return PanelRoute::Generic;
    }
    let d = sample.relative_degree();
    if fused && !F::gemm_capability(m, k, n).panels {
        return PanelRoute::Generic;
    }
    if fused
        && matches!(
            threshold,
            PanelThreshold::Structural | PanelThreshold::FusedStructural
        )
    {
        let capability = F::Base::gemm_capability(m, k, n);
        if capability.lane_width <= 1 && !capability.panels {
            return PanelRoute::Generic;
        }
    }
    let min_volume = match threshold {
        PanelThreshold::Structural | PanelThreshold::FusedStructural => {
            structural_min_volume::<F::Base>(d, m, k, n)
        }
        PanelThreshold::MinVolume(volume) => volume,
        PanelThreshold::Generic => return PanelRoute::Generic,
    };
    let volume = m.saturating_mul(k).saturating_mul(n);
    if volume >= min_volume {
        PanelRoute::Panels {
            relative_degree: d,
            base_products: base_product_count(d),
        }
    } else {
        PanelRoute::Generic
    }
}

/// Reusable panel storage for [`panel_gemm`]: the `d` coefficient panels of
/// each operand and the coefficients of one output cell.
#[cfg(not(verify_lean))]
pub struct PanelWorkspace<B: FiniteField> {
    a_panels: Vec<FieldMatrix<B>>,
    b_panels: Vec<FieldMatrix<B>>,
    cell: Vec<B>,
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
        }
    }
}

#[cfg(not(verify_lean))]
impl<B: FiniteField> Default for PanelWorkspace<B> {
    fn default() -> Self {
        Self::new()
    }
}

/// `out ← alpha · a · b + beta · out` through [`base_product_count`]`(d)`
/// base-field products of coefficient panels, for any shape.
///
/// `a`, `b` and `out` are views of any row stride. An empty inner dimension
/// gives `out ← beta · out`, and an empty output is left untouched.
///
/// Each output cell is `alpha · p + beta · c` in the carrier's arithmetic,
/// as on the generic route, so the runtime-field checks of that arithmetic
/// apply to `alpha`, `beta` and `out` whatever their values.
///
/// # Panics
///
/// Panics if `a.cols() != b.rows()` or `out` is not `a.rows() × b.cols()`,
/// and wherever the carrier's own arithmetic panics for these operands, as
/// for elements of different runtime fields.
///
/// # Complexity
///
/// $K(d)$ base-field products of shape `m × k` by `k × n`, plus
/// $O(K(d)(mk + kn) + d^2 mn)$ base-field operations for the panel gather,
/// the Karatsuba operand sums and recombination at every recursion level,
/// the fold and the scatter.
#[cfg(not(verify_lean))]
pub fn panel_gemm<F: PanelCarrier, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    workspace: &mut PanelWorkspace<F::Base>,
) {
    panel_gemm_with_observations(alpha, a, b, beta, out, workspace, true);
}

#[cfg(not(verify_lean))]
fn panel_gemm_with_observations<
    F: PanelCarrier,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
>(
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    workspace: &mut PanelWorkspace<F::Base>,
    record_observations: bool,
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
        for i in 0..m {
            for j in 0..n {
                let v = beta.clone() * out.get(i, j);
                out.set(i, j, v);
            }
        }
        return;
    }
    let template = a.get(0, 0);
    let d = template.relative_degree();
    let base_zero = template.coefficient(0).zero_like();
    gather(a, &template, d, &mut workspace.a_panels);
    gather(b, &template, d, &mut workspace.b_panels);
    let mut base_products = 0;
    let mut coefficients = karatsuba(
        &workspace.a_panels,
        &workspace.b_panels,
        &base_zero,
        &mut base_products,
        record_observations,
    );
    fold(&template, d, &mut coefficients, &base_zero);
    let cell = &mut workspace.cell;
    for i in 0..m {
        for j in 0..n {
            cell.clear();
            cell.extend(
                coefficients[..d]
                    .iter()
                    .map(|c| c.as_data_slice()[i * n + j].clone()),
            );
            let product = F::from_coefficients_unchecked(&template, cell);
            let v = alpha.clone() * product + beta.clone() * out.get(i, j);
            out.set(i, j, v);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    if record_observations {
        record_panel_observation(d, base_products);
    }
}

/// The [`FiniteField::try_panel_gemm`] body every carrier shares: runs
/// [`panel_gemm`] with a fresh workspace when [`panel_route`] selects the
/// panels, and declines otherwise.
#[cfg(not(verify_lean))]
pub(crate) fn offer<F: PanelCarrier, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    threshold: PanelThreshold,
    record_observations: bool,
) -> bool {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if m == 0 || k == 0 || n == 0 {
        // No element to read the relative degree from; `panel_route`
        // reports such shapes as generic.
        return false;
    }
    let sample = a.get(0, 0);
    let route = if threshold == PanelThreshold::FusedStructural {
        fused_panel_route(&sample, m, k, n, PanelThreshold::Structural)
    } else {
        panel_route(&sample, m, k, n, threshold)
    };
    if route == PanelRoute::Generic {
        return false;
    }
    panel_gemm_with_observations(
        alpha,
        a,
        b,
        beta,
        out,
        &mut PanelWorkspace::new(),
        record_observations,
    );
    true
}

/// Expands, inside a carrier's `FiniteField` impl, to the
/// [`FiniteField::try_panel_gemm`] override that hands the product to
/// [`offer`]. Builds under `cfg(verify_lean)` keep the declining default.
macro_rules! panel_gemm_hook {
    () => {
        #[cfg(not(verify_lean))]
        #[inline]
        fn gemm_capability(
            _m: usize,
            _k: usize,
            _n: usize,
        ) -> $crate::field::panel_gemm::GemmCapability {
            $crate::field::panel_gemm::GemmCapability {
                classical: false,
                panels: true,
                lane_width: 1,
            }
        }
        #[cfg(not(verify_lean))]
        #[inline]
        fn try_panel_gemm<A, B>(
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
            $crate::field::panel_gemm::offer(alpha, a, b, beta, out, threshold, record_observations)
        }
    };
}
pub(crate) use panel_gemm_hook;

/// Fills `panels[i]` with the coefficients of $t^i$ of `view`, reusing the
/// panel storage when its shape already matches.
#[cfg(not(verify_lean))]
fn gather<F: PanelCarrier, A: MatrixLike<F> + ?Sized>(
    view: &A,
    template: &F,
    d: usize,
    panels: &mut Vec<FieldMatrix<F::Base>>,
) {
    let (rows, cols) = (view.rows(), view.cols());
    let reusable = panels.len() == d && panels.iter().all(|p| p.shape() == (rows, cols));
    if !reusable {
        let zero = template.coefficient(0).zero_like();
        panels.clear();
        panels.extend((0..d).map(|_| {
            FieldMatrix::from_raw_parts(rows, cols, FieldVec::zeros_from(rows * cols, &zero))
        }));
    }
    for r in 0..rows {
        for c in 0..cols {
            let element = view.get(r, c);
            template.assert_same_field(&element);
            for (i, panel) in panels.iter_mut().enumerate() {
                panel.as_data_mut_slice()[r * cols + c].clone_from(element.coefficient(i));
            }
        }
    }
}

/// The `2d - 1` coefficient matrices of $(\sum_i a_i t^i)(\sum_j b_j t^j)$
/// from [`base_product_count`]`(d)` base products, counted in `products`.
#[cfg(not(verify_lean))]
fn karatsuba<B: FiniteField>(
    a: &[FieldMatrix<B>],
    b: &[FieldMatrix<B>],
    zero: &B,
    products: &mut usize,
    record_observations: bool,
) -> Vec<FieldMatrix<B>> {
    let d = a.len();
    debug_assert_eq!(d, b.len());
    match d {
        1 => vec![base_product(&a[0], &b[0], products, record_observations)],
        2 => {
            let p0 = base_product(&a[0], &b[0], products, record_observations);
            let p2 = base_product(&a[1], &b[1], products, record_observations);
            let mut p1 = base_product(
                &sum(&a[0], &a[1]),
                &sum(&b[0], &b[1]),
                products,
                record_observations,
            );
            sub_assign(&mut p1, &p0);
            sub_assign(&mut p1, &p2);
            vec![p0, p1, p2]
        }
        3 => {
            let p0 = base_product(&a[0], &b[0], products, record_observations);
            let p1 = base_product(&a[1], &b[1], products, record_observations);
            let p2 = base_product(&a[2], &b[2], products, record_observations);
            let mut p01 = base_product(
                &sum(&a[0], &a[1]),
                &sum(&b[0], &b[1]),
                products,
                record_observations,
            );
            let mut p02 = base_product(
                &sum(&a[0], &a[2]),
                &sum(&b[0], &b[2]),
                products,
                record_observations,
            );
            let mut p12 = base_product(
                &sum(&a[1], &a[2]),
                &sum(&b[1], &b[2]),
                products,
                record_observations,
            );
            sub_assign(&mut p01, &p0);
            sub_assign(&mut p01, &p1);
            sub_assign(&mut p02, &p0);
            sub_assign(&mut p02, &p2);
            add_assign(&mut p02, &p1);
            sub_assign(&mut p12, &p1);
            sub_assign(&mut p12, &p2);
            vec![p0, p01, p02, p12, p2]
        }
        _ => {
            let h = d.div_ceil(2);
            let (a_lo, a_hi) = a.split_at(h);
            let (b_lo, b_hi) = b.split_at(h);
            let low = karatsuba(a_lo, b_lo, zero, products, record_observations);
            let high = karatsuba(a_hi, b_hi, zero, products, record_observations);
            let a_mid: Vec<_> = (0..h).map(|i| sum_padded(&a_lo[i], a_hi.get(i))).collect();
            let b_mid: Vec<_> = (0..h).map(|i| sum_padded(&b_lo[i], b_hi.get(i))).collect();
            let mut mid = karatsuba(&a_mid, &b_mid, zero, products, record_observations);
            for (i, term) in mid.iter_mut().enumerate() {
                sub_assign(term, &low[i]);
                if let Some(high_term) = high.get(i) {
                    sub_assign(term, high_term);
                }
            }
            let (rows, cols) = low[0].shape();
            let mut out: Vec<_> = (0..2 * d - 1)
                .map(|_| {
                    FieldMatrix::from_raw_parts(rows, cols, FieldVec::zeros_from(rows * cols, zero))
                })
                .collect();
            for (i, term) in low.iter().enumerate() {
                add_assign(&mut out[i], term);
            }
            for (i, term) in high.iter().enumerate() {
                add_assign(&mut out[i + 2 * h], term);
            }
            for (i, term) in mid.iter().enumerate() {
                add_assign(&mut out[i + h], term);
            }
            out
        }
    }
}

/// Rewrites $t^h$ for $h \ge d$ by $t^d = -\sum_{i<d} f_i t^i$, from the top
/// coefficient down, leaving the reduced coefficients in `coefficients[..d]`.
#[cfg(not(verify_lean))]
fn fold<F: PanelCarrier>(
    template: &F,
    d: usize,
    coefficients: &mut [FieldMatrix<F::Base>],
    zero: &F::Base,
) {
    let negated: Vec<F::Base> = (0..d).map(|i| -template.modulus_coefficient(i)).collect();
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

#[cfg(not(verify_lean))]
fn base_product<B: FiniteField>(
    x: &FieldMatrix<B>,
    y: &FieldMatrix<B>,
    products: &mut usize,
    record_observations: bool,
) -> FieldMatrix<B> {
    *products += 1;
    if record_observations {
        gemm(x, y)
    } else {
        gemm_tiled_with::<B, GEMM_ROW_TILE, GEMM_COL_TILE, QuietObservations>(
            x,
            y,
            PanelThreshold::Structural,
        )
    }
}

#[cfg(not(verify_lean))]
fn sum<B: FiniteField>(x: &FieldMatrix<B>, y: &FieldMatrix<B>) -> FieldMatrix<B> {
    let mut out = x.clone();
    add_assign(&mut out, y);
    out
}

#[cfg(not(verify_lean))]
fn sum_padded<B: FiniteField>(x: &FieldMatrix<B>, y: Option<&FieldMatrix<B>>) -> FieldMatrix<B> {
    match y {
        Some(y) => sum(x, y),
        None => x.clone(),
    }
}

#[cfg(not(verify_lean))]
fn add_assign<B: FiniteField>(dst: &mut FieldMatrix<B>, src: &FieldMatrix<B>) {
    for (x, y) in dst.as_data_mut_slice().iter_mut().zip(src.as_data_slice()) {
        *x += y;
    }
}

#[cfg(not(verify_lean))]
fn sub_assign<B: FiniteField>(dst: &mut FieldMatrix<B>, src: &FieldMatrix<B>) {
    for (x, y) in dst.as_data_mut_slice().iter_mut().zip(src.as_data_slice()) {
        *x = x.clone() - y;
    }
}

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
static OBSERVED_RELATIVE_DEGREE: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
static OBSERVED_BASE_PRODUCTS: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
fn record_panel_observation(d: usize, base_products: usize) {
    OBSERVED_RELATIVE_DEGREE.store(d, Ordering::Relaxed);
    OBSERVED_BASE_PRODUCTS.store(base_products, Ordering::Relaxed);
}

/// Clears the test-support observation of the last completed
/// [`panel_gemm`] call.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
pub fn reset_panel_observation() {
    record_panel_observation(0, 0);
}

/// The route of the last completed [`panel_gemm`] call since
/// [`reset_panel_observation`], with the base products it actually ran;
/// `None` when none completed. A tower's outermost call completes last.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
#[cfg(not(verify_lean))]
pub fn last_panel_observation() -> Option<PanelRoute> {
    match OBSERVED_RELATIVE_DEGREE.load(Ordering::Relaxed) {
        0 => None,
        relative_degree => Some(PanelRoute::Panels {
            relative_degree,
            base_products: OBSERVED_BASE_PRODUCTS.load(Ordering::Relaxed),
        }),
    }
}

//! Extension-field matrix product through base-field products.
//!
//! An `m × k` matrix $A$ over an extension carrier of relative degree $d$
//! splits into coefficient panels $A = \sum_{i<d} A_i t^i$ over the
//! carrier's immediate base field, and likewise $B = \sum_{j<d} B_j t^j$.
//! [`panel_gemm`] uses evaluation/interpolation or Karatsuba according to its
//! documented selection rule; [`base_product_count`] gives the Karatsuba
//! count. Interpolation and reduction by the actual monic modulus form one
//! matrix over the immediate base field. Each base
//! product re-enters [`crate::field::matrix::gemm`], so towers recurse.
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
        PanelThreshold::Karatsuba | PanelThreshold::EvaluationInterpolation => 0,
        PanelThreshold::Generic => return PanelRoute::Generic,
    };
    let volume = m.saturating_mul(k).saturating_mul(n);
    if volume >= min_volume {
        let algorithm = select_algorithm(
            sample,
            (m, k, n),
            match threshold {
                PanelThreshold::Karatsuba => Some(PanelAlgorithm::Karatsuba),
                PanelThreshold::EvaluationInterpolation => {
                    Some(PanelAlgorithm::EvaluationInterpolation)
                }
                _ => None,
            },
        );
        PanelRoute::Panels {
            relative_degree: d,
            base_products: match algorithm {
                PanelAlgorithm::Karatsuba => base_product_count(d),
                PanelAlgorithm::EvaluationInterpolation => 2 * d - 1,
            },
            algorithm,
        }
    } else {
        PanelRoute::Generic
    }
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
    sample: &F,
    shape: (usize, usize, usize),
    forced: Option<PanelAlgorithm>,
) -> PanelAlgorithm {
    match forced {
        Some(PanelAlgorithm::Karatsuba) => PanelAlgorithm::Karatsuba,
        Some(PanelAlgorithm::EvaluationInterpolation) => {
            assert!(
                has_evaluation_points(sample),
                "evaluation/interpolation needs 2d - 2 distinct prime-subfield points"
            );
            PanelAlgorithm::EvaluationInterpolation
        }
        None if sample.relative_degree() >= 3
            && has_evaluation_points(sample)
            && F::Base::gemm_capability(shape.0, shape.1, shape.2).lane_width <= 4 =>
        {
            PanelAlgorithm::EvaluationInterpolation
        }
        None => PanelAlgorithm::Karatsuba,
    }
}

/// Reusable panel storage for [`panel_gemm`]: the `d` coefficient panels of
/// each operand, evaluated operands, reduced result panels, and one output
/// cell. The evaluation/interpolation map is cached for the workspace's modulus.
#[cfg(not(verify_lean))]
pub struct PanelWorkspace<B: FiniteField> {
    a_panels: Vec<FieldMatrix<B>>,
    b_panels: Vec<FieldMatrix<B>>,
    cell: Vec<B>,
    algorithm: Option<PanelAlgorithm>,
    evaluation: Option<EvaluationPlan<B>>,
    evaluated_a: Vec<FieldMatrix<B>>,
    evaluated_b: Vec<FieldMatrix<B>>,
    point_product: Option<FieldMatrix<B>>,
    coefficients: Vec<FieldMatrix<B>>,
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
            evaluated_a: Vec::new(),
            evaluated_b: Vec::new(),
            point_product: None,
            coefficients: Vec::new(),
        }
    }

    /// Overrides the base-product algorithm of [`panel_gemm`]. `None`
    /// restores selection by degree, prime-subfield points and the immediate
    /// base's whole-product lane width.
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

/// `out ← alpha · a · b + beta · out` through coefficient panels, for any
/// shape. The default selects evaluation/interpolation when `d >= 3`,
/// `p >= 2d - 2` and the immediate base's whole-product capability reports at
/// most four lanes (including scalar lane width 1), because its evaluation
/// and interpolation passes cost $O(d(2d-1))$ panel operations per product,
/// which a packed-lane base product does not repay; otherwise it uses
/// [`base_product_count`]`(d)` Karatsuba products.
/// [`PanelWorkspace::set_algorithm`] overrides this selection.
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
/// when evaluation is forced with insufficient prime-subfield points,
/// and wherever the carrier's own arithmetic panics for these operands, as
/// for elements of different runtime fields.
///
/// # Complexity
///
/// $2d - 1$ or $K(d)$ base-field products of shape `m × k` by `k × n`, plus
/// $O(K(d)(mk + kn) + d^2 mn)$ base-field operations for the panel gather,
/// the Karatsuba operand sums and recombination at every recursion level,
/// the fold and the scatter. Evaluation uses $O(d^2(mk + kn + mn))$
/// base operations. Its $d \times (2d - 1)$ interpolation/fold matrix is
/// cached in the workspace for its modulus; constructing it takes $O(d^3)$
/// base operations. All evaluation buffers belong to the workspace.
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
    let algorithm = select_algorithm(&template, (m, k, n), workspace.algorithm);
    match algorithm {
        PanelAlgorithm::Karatsuba => {
            workspace.coefficients = karatsuba(
                &workspace.a_panels,
                &workspace.b_panels,
                &base_zero,
                &mut base_products,
                record_observations,
            );
            fold(&template, d, &mut workspace.coefficients, &base_zero);
        }
        PanelAlgorithm::EvaluationInterpolation => {
            evaluation_product(
                &template,
                workspace,
                &mut base_products,
                record_observations,
            );
        }
    }
    let coefficients = &workspace.coefficients;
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
        record_panel_observation(d, base_products, algorithm);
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
    let PanelRoute::Panels { algorithm, .. } = route else {
        return false;
    };
    let mut workspace = PanelWorkspace::new();
    workspace.set_algorithm(Some(algorithm));
    panel_gemm_with_observations(alpha, a, b, beta, out, &mut workspace, record_observations);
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
        fold(sample, d, &mut rows, &zero);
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

    fn matches<F: PanelCarrier<Base = B>>(&self, sample: &F) -> bool {
        self.modulus.len() == sample.relative_degree()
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
            leading_value = leading_value * point;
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
    if panels.len() != count || panels.iter().any(|p| p.shape() != (rows, cols)) {
        panels.clear();
        panels.extend((0..count).map(|_| {
            FieldMatrix::from_raw_parts(rows, cols, FieldVec::zeros_from(rows * cols, zero))
        }));
    } else {
        for panel in panels {
            for x in panel.as_data_mut_slice() {
                x.clone_from(zero);
            }
        }
    }
}

#[cfg(not(verify_lean))]
fn scaled_add_assign<B: FiniteField>(
    dst: &mut FieldMatrix<B>,
    factor: &B,
    src: &FieldMatrix<B>,
    scratch: &mut B,
) {
    if factor.is_zero() {
        return;
    }
    if factor.is_one() {
        add_assign(dst, src);
    } else if (-factor.clone()).is_one() {
        sub_assign(dst, src);
    } else {
        for (x, y) in dst.as_data_mut_slice().iter_mut().zip(src.as_data_slice()) {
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
        scaled_add_assign(out, factor, panel, scratch);
    }
}

#[cfg(not(verify_lean))]
fn evaluation_product<F: PanelCarrier>(
    template: &F,
    workspace: &mut PanelWorkspace<F::Base>,
    products: &mut usize,
    record_observations: bool,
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
    size_panels(&mut workspace.evaluated_a, 1, m, k, &zero);
    size_panels(&mut workspace.evaluated_b, 1, k, n, &zero);
    size_panels(&mut workspace.coefficients, d, m, n, &zero);
    let mut scratch = zero.clone();
    for (j, weights) in plan.evaluation.iter().enumerate() {
        evaluate(
            &mut workspace.evaluated_a[0],
            &workspace.a_panels,
            weights,
            &zero,
            &mut scratch,
        );
        evaluate(
            &mut workspace.evaluated_b[0],
            &workspace.b_panels,
            weights,
            &zero,
            &mut scratch,
        );
        workspace.point_product = Some(base_product(
            &workspace.evaluated_a[0],
            &workspace.evaluated_b[0],
            products,
            record_observations,
        ));
        let product = workspace.point_product.as_ref().expect("point product");
        for (i, coefficient) in workspace.coefficients.iter_mut().enumerate() {
            scaled_add_assign(
                coefficient,
                &plan.recombination.as_data_slice()[i * r + j],
                product,
                &mut scratch,
            );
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
static OBSERVED_ALGORITHM: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
static OBSERVED_RELATIVE_DEGREE: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
static OBSERVED_BASE_PRODUCTS: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
fn record_panel_observation(d: usize, base_products: usize, algorithm: PanelAlgorithm) {
    OBSERVED_ALGORITHM.store(
        usize::from(algorithm == PanelAlgorithm::EvaluationInterpolation),
        Ordering::Relaxed,
    );
    OBSERVED_RELATIVE_DEGREE.store(d, Ordering::Relaxed);
    OBSERVED_BASE_PRODUCTS.store(base_products, Ordering::Relaxed);
}

/// Clears the test-support observation of the last completed
/// [`panel_gemm`] call.
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
pub fn reset_panel_observation() {
    record_panel_observation(0, 0, PanelAlgorithm::Karatsuba);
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
            algorithm: if OBSERVED_ALGORITHM.load(Ordering::Relaxed) == 0 {
                PanelAlgorithm::Karatsuba
            } else {
                PanelAlgorithm::EvaluationInterpolation
            },
        }),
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

    fn mix(state: u64) -> u64 {
        let mut z = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// `p - 1` for every seed divisible by 7, uniform otherwise.
    fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
        if seed.is_multiple_of(7) {
            Fp::new(P - 1)
        } else {
            Fp::new(mix(seed) % P)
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

    fn check_karatsuba<const P: u64>(d: usize, (m, k, n): (usize, usize, usize), salt: u64) {
        let zero = Fp::<P>::new(0);
        let a: Vec<_> = (0..d)
            .map(|s| random_matrix::<P>(m, k, salt + s as u64))
            .collect();
        let b: Vec<_> = (0..d)
            .map(|t| random_matrix::<P>(k, n, salt + 100 + t as u64))
            .collect();
        let mut products = 0;
        let coefficients = karatsuba(&a, &b, &zero, &mut products, false);
        assert_eq!(products, base_product_count(d), "d = {d}");
        assert_eq!(coefficients.len(), 2 * d - 1, "d = {d}");
        for (h, coefficient) in coefficients.iter().enumerate() {
            let mut schoolbook = FieldMatrix::new(m, n, zero);
            for (s, a_s) in a.iter().enumerate() {
                for (t, b_t) in b.iter().enumerate() {
                    if s + t == h {
                        add_assign(&mut schoolbook, &naive_product(a_s, b_t));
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
                check_karatsuba::<P62>(d, shape, 7 * d as u64);
                check_karatsuba::<11>(d, shape, 13 * d as u64);
            }
        }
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
        fold(&template, R, &mut out, &Fp::new(0));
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
}

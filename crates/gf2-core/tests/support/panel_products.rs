use gf2_core::field::panel_gemm::{
    base_product_count, PanelAlgorithm, PanelCarrier, PanelRoute, PanelThreshold,
};
use gf2_core::field::FiniteField;
use gf2_core::reference::Routes;

pub fn concurrent<B: FiniteField>(
    routes: Routes,
    degree: usize,
    algorithm: PanelAlgorithm,
    shape: (usize, usize, usize),
) -> bool {
    let (m, k, n) = shape;
    let has_grain = degree <= 2 || algorithm != PanelAlgorithm::Karatsuba || {
        let lanes = B::gemm_capability(routes, m, k, n).lane_width.max(1);
        let l2 = gf2_core::tuning::host_caches().l2;
        let chunks = m.saturating_mul(n).saturating_mul(k.div_ceil(lanes));
        chunks >= (l2 / std::mem::size_of::<B>().max(1)).max(1)
    };
    #[cfg(feature = "parallel")]
    let multiple_workers = rayon::current_num_threads() > 1;
    #[cfg(not(feature = "parallel"))]
    let multiple_workers = false;
    multiple_workers && B::CONCURRENT_PANEL_PRODUCTS.is_some() && degree > 1 && has_grain
}

#[cfg(feature = "parallel")]
pub fn each_pool(check: impl Fn() + Send + Sync) {
    for workers in [1, 2, 3, 6] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(&check);
    }
    check();
}

pub fn install_wide(route: gf2_core::tuning::MontgomeryGemmRoute) {
    use gf2_core::tuning::{self, CoreSelectors, CoreTuning, MontgomeryGemm};
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_montgomery(MontgomeryGemm {
        route,
        ..Default::default()
    });
    tuning::install(crate::support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

/// Whether the prime subfield supplies the `2d − 2` distinct finite points.
pub fn enough_points<F: PanelCarrier>(sample: &F) -> bool {
    let mut point = sample.coefficient(0).zero_like();
    let one = point.one_like();
    (0..2 * sample.relative_degree().saturating_sub(1)).all(|i| {
        let distinct = i == 0 || !point.is_zero();
        point += &one;
        distinct
    })
}

/// The byte lanes of a compact evaluation product: a byte-residue product of
/// the base at the shape, enough points, and `(2d − 1)(p − 1)²` within a
/// `u16` lane.
pub fn compact_lanes<F: PanelCarrier>(
    routes: Routes,
    sample: &F,
    (m, k, n): (usize, usize, usize),
) -> Option<usize> {
    let d = sample.relative_degree();
    if d < 2 || !enough_points(sample) {
        return None;
    }
    let residues = F::Base::compact_residues(routes, m, k, n)?;
    let p = usize::from(residues.modulus);
    ((2 * d - 1) * (p - 1) * (p - 1) <= usize::from(u16::MAX)).then_some(residues.lane_width)
}

/// Interpolation at `0, 1, …, 2d − 3` and infinity followed by reduction
/// modulo the carrier's modulus, `d` rows of `2d − 1` weights.
fn recombination<F: PanelCarrier>(sample: &F) -> Vec<Vec<F::Base>> {
    let d = sample.relative_degree();
    let r = 2 * d - 1;
    let zero = sample.coefficient(0).zero_like();
    let one = zero.one_like();
    // [V | I] for the Vandermonde rows of the points, infinity selecting t^(r-1).
    let mut rows: Vec<Vec<F::Base>> = (0..r)
        .map(|j| {
            let mut row = vec![zero.clone(); 2 * r];
            if j + 1 == r {
                row[r - 1] = one.clone();
            } else {
                let mut x = zero.clone();
                for _ in 0..j {
                    x += &one;
                }
                let mut power = one.clone();
                for slot in &mut row[..r] {
                    *slot = power.clone();
                    power = power * x.clone();
                }
            }
            row[r + j] = one.clone();
            row
        })
        .collect();
    for c in 0..r {
        let pivot = (c..r).find(|&i| !rows[i][c].is_zero()).expect("invertible");
        rows.swap(c, pivot);
        let inverse = rows[c][c].inv().expect("nonzero pivot");
        for x in &mut rows[c] {
            *x = x.clone() * inverse.clone();
        }
        for i in 0..r {
            if i != c && !rows[i][c].is_zero() {
                let factor = rows[i][c].clone();
                let pivot_row = rows[c].clone();
                for (x, y) in rows[i].iter_mut().zip(pivot_row) {
                    *x = x.clone() - factor.clone() * y;
                }
            }
        }
    }
    // Column e of the fold holds t^e modulo the modulus.
    let mut fold = Vec::with_capacity(r);
    let mut power = vec![zero.clone(); d];
    power[0] = one.clone();
    for _ in 0..r {
        fold.push(power.clone());
        let carry = power[d - 1].clone();
        power.rotate_right(1);
        power[0] = zero.clone();
        for (i, slot) in power.iter_mut().enumerate() {
            *slot = slot.clone() - carry.clone() * sample.modulus_coefficient(i);
        }
    }
    (0..d)
        .map(|i| {
            (0..r)
                .map(|j| {
                    (0..r).fold(zero.clone(), |sum, e| {
                        sum + fold[e][i].clone() * rows[e][r + j].clone()
                    })
                })
                .collect()
        })
        .collect()
}

/// The documented automatic selection: evaluation for `d ≥ 3` with enough
/// points on a base of at most four lanes, compact evaluation where its
/// saved byte-kernel vectors cover its `u16` transform vectors, and Karatsuba
/// otherwise.
pub fn default_algorithm<F: PanelCarrier>(
    routes: Routes,
    sample: &F,
    (m, k, n): (usize, usize, usize),
) -> PanelAlgorithm {
    let d = sample.relative_degree();
    if d >= 3 && enough_points(sample) && F::Base::gemm_capability(routes, m, k, n).lane_width <= 4
    {
        return PanelAlgorithm::EvaluationInterpolation;
    }
    let saved = base_product_count(d).saturating_sub(2 * d - 1);
    let Some(lanes) = compact_lanes(routes, sample, (m, k, n)).filter(|_| saved > 0) else {
        return PanelAlgorithm::Karatsuba;
    };
    // Points 1, …, 2d − 3 weigh every panel; zero and infinity select one.
    let evaluation_terms = (2 * d - 3) * (d + 1);
    let recombination_terms = recombination(sample)
        .iter()
        .flatten()
        .filter(|w| !w.is_zero())
        .count();
    let saved = saved * m * n * k.div_ceil(lanes);
    let transforms = (evaluation_terms * (m * k + k * n) + recombination_terms * m * n)
        .div_ceil(lanes.div_ceil(2));
    if saved >= transforms {
        PanelAlgorithm::EvaluationInterpolation
    } else {
        PanelAlgorithm::Karatsuba
    }
}

/// The route a non-empty panel product reports under `threshold`.
pub fn expected_route<F: PanelCarrier>(
    routes: Routes,
    sample: &F,
    threshold: PanelThreshold,
    (m, k, n): (usize, usize, usize),
) -> PanelRoute {
    let d = sample.relative_degree();
    let algorithm = match threshold {
        PanelThreshold::Karatsuba => PanelAlgorithm::Karatsuba,
        PanelThreshold::EvaluationInterpolation => PanelAlgorithm::EvaluationInterpolation,
        _ => default_algorithm(routes, sample, (m, k, n)),
    };
    let evaluation = algorithm == PanelAlgorithm::EvaluationInterpolation;
    let compact = evaluation && compact_lanes(routes, sample, (m, k, n)).is_some();
    // Compact products share the pool only with their point evaluation.
    let operand = m.max(n) * k * std::mem::size_of::<F::Base>();
    let pooled = operand
        >= gf2_core::tuning::active()
            .gemm()
            .panel_evaluation_min_operand_bytes()
            .unwrap_or(gf2_core::tuning::host_caches().l2);
    PanelRoute::Panels {
        relative_degree: d,
        concurrent: concurrent::<F::Base>(routes, d, algorithm, (m, k, n)) && (!compact || pooled),
        base_products: if evaluation {
            2 * d - 1
        } else {
            base_product_count(d)
        },
        algorithm,
        compact,
    }
}

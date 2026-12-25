//! Lagrange polynomial interpolation over any [`FiniteField`]: each entry
//! point returns the unique polynomial of degree at most `n − 1` through `n`
//! points with distinct `x_i`, or [`InterpolationError::DuplicatePoint`].

use crate::field::batch_ops::batch_inverse;
use crate::field::poly::subproduct_tree;
use crate::field::resources::mixed_witness;
use crate::field::{FieldPoly, FiniteField, TwoAdicField};
use std::fmt;

/// The selected arm of the [`interpolate`] / [`interpolate_two_adic`]
/// point-count dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterpolateRoute {
    /// Use the quadratic barycentric [`interpolate_barycentric`].
    Barycentric,
    /// Use the subproduct-tree fast path: [`interpolate_fast`] for
    /// [`interpolate`], [`interpolate_fast_two_adic`] for
    /// [`interpolate_two_adic`].
    SubproductTree,
}

/// Reports the [`interpolate`] / [`interpolate_two_adic`] arm
/// for a point count: the subproduct tree from two points, barycentric below.
///
/// The crossover is the smallest count at which the arms differ: both return
/// a constant without arithmetic for `n ≤ 1`. Beyond the shared
/// [`FieldPoly::from_roots`] and duplicate scan, leading-order counts are as
/// follows.
///
/// - Barycentric: `4n²` multiplications, `4n²` additions and `n²` field
///   divisions. These come from the denominators `Π(x_i − x_j)`, the `n`
///   exact divisions of `M` by `x − x_i`, and scaling and accumulating each
///   quotient.
/// - Tree with schoolbook products: `2.5n²` multiplications and `2.5n²`
///   additions. These come from Horner on `M′` at the `n` points, the
///   [`build_subproduct_tree`](super::poly::build_subproduct_tree) products and the upward merges.
///
/// The barycentric arm exceeds the tree arm in every operation kind, so the
/// order holds for any field's relative costs. Karatsuba and NTT products
/// beneath the tree arm only lower its count. On `Fp<65537>` the
/// recorded calibration of @/issue/eaae1b56 found the tree faster at every
/// count from 2 for both dispatchers.
#[must_use]
pub fn interpolate_route(points_len: usize) -> InterpolateRoute {
    if points_len < 2 {
        InterpolateRoute::Barycentric
    } else {
        InterpolateRoute::SubproductTree
    }
}

/// Interpolates through `points`, routed by [`interpolate_route`]:
/// [`interpolate_barycentric`] below two points and [`interpolate_fast`] from
/// two.
///
/// **Empty input** returns the zero polynomial. **Single point** `(x, y)`
/// returns the constant polynomial `y`.
///
/// # Errors
///
/// Returns [`InterpolationError::DuplicatePoint`] if any two `x_i` coincide.
///
/// # Complexity
///
/// `O(n²)` field operations on the [`interpolate_barycentric`] route and
/// `O(n² log n)` on the [`interpolate_fast`] route.
pub fn interpolate<F: FiniteField>(points: &[(F, F)]) -> Result<FieldPoly<F>, InterpolationError> {
    match interpolate_route(points.len()) {
        InterpolateRoute::Barycentric => interpolate_barycentric(points),
        InterpolateRoute::SubproductTree => interpolate_fast(points),
    }
}

/// [`TwoAdicField`]-specialised sibling of [`interpolate`].
///
/// Routes as [`interpolate`], with [`interpolate_fast_two_adic`] as the
/// subproduct-tree arm.
///
/// # Errors
///
/// Returns [`InterpolationError::DuplicatePoint`] if any two `x_i` coincide.
///
/// # Complexity
///
/// `O(n²)` field operations on the [`interpolate_barycentric`] route and
/// `O(n² log n)` on the [`interpolate_fast_two_adic`] route.
pub fn interpolate_two_adic<F: TwoAdicField>(
    points: &[(F, F)],
) -> Result<FieldPoly<F>, InterpolationError> {
    match interpolate_route(points.len()) {
        InterpolateRoute::Barycentric => interpolate_barycentric(points),
        InterpolateRoute::SubproductTree => interpolate_fast_two_adic(points),
    }
}

/// Error returned by [`interpolate`] and [`interpolate_fast`] when the
/// input is invalid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum InterpolationError {
    /// Two input points share the same `x`-coordinate, making the interpolation
    /// problem under-determined.
    ///
    /// `index_a < index_b` is guaranteed; `index_a` is the first occurrence and
    /// `index_b` is the second.
    DuplicatePoint {
        /// Index of the first point with this `x`-coordinate.
        index_a: usize,
        /// Index of the second (or later) point sharing `x` with `index_a`.
        index_b: usize,
    },
}

impl fmt::Display for InterpolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InterpolationError::DuplicatePoint { index_a, index_b } => write!(
                f,
                "duplicate x-coordinate: points[{index_a}] and points[{index_b}] share the same x"
            ),
        }
    }
}

/// Computes the formal derivative `f'(x) = Σ i · a_i · x^{i-1}` of `f`.
///
/// The index `i` is formed by repeated field addition of one, so terms with
/// `i` a multiple of the characteristic vanish.
pub fn formal_derivative<F: FiniteField>(f: &FieldPoly<F>) -> FieldPoly<F> {
    let n = f.len();
    if n <= 1 {
        return FieldPoly::new(vec![]);
    }

    let w = mixed_witness(f.iter().skip(1));
    let sample = f.try_coeff(1).unwrap();
    let one = match w {
        Some(w) => sample.rebind_like(w).one_like(),
        None => sample.one_like(),
    };

    let mut deriv_coeffs: Vec<F> = Vec::with_capacity(n - 1);
    let mut i_field = one.clone(); // i = 1 for the first derivative term
    for i in 1..n {
        let ai = f.try_coeff(i).unwrap();
        let a = match w {
            Some(w) => ai.rebind_like(w),
            None => ai.clone(),
        };
        deriv_coeffs.push(i_field.clone() * a);
        i_field += one.clone();
    }

    FieldPoly::new(deriv_coeffs)
}

fn coordinates<F: FiniteField>(points: &[(F, F)]) -> (Vec<F>, Vec<F>) {
    if let Some(w) = mixed_witness(points.iter().flat_map(|(x, y)| [x, y])) {
        points
            .iter()
            .map(|(x, y)| (x.rebind_like(w), y.rebind_like(w)))
            .unzip()
    } else {
        points.iter().cloned().unzip()
    }
}

/// Scans for the first pair of duplicate x-coordinates in O(n²).
fn check_no_duplicate_x<F: FiniteField>(points: &[(F, F)]) -> Result<(), InterpolationError> {
    for i in 0..points.len() {
        for j in (i + 1)..points.len() {
            if points[i].0 == points[j].0 {
                return Err(InterpolationError::DuplicatePoint {
                    index_a: i,
                    index_b: j,
                });
            }
        }
    }
    Ok(())
}

/// Lagrange interpolation via the **barycentric form** in O(n²).
///
/// Given `n` distinct (x, y) pairs, returns the unique polynomial of degree
/// at most `n − 1` satisfying `L(x_i) = y_i`.
///
/// **Empty input** returns the zero polynomial. **Single point** `(x, y)`
/// returns the constant polynomial `y`.
///
/// # Errors
///
/// Returns [`InterpolationError::DuplicatePoint`] with the indices of the
/// first pair sharing an `x`-coordinate.
///
/// # Complexity
///
/// `O(n²)` field operations and one field inversion.
pub fn interpolate_barycentric<F: FiniteField>(
    points: &[(F, F)],
) -> Result<FieldPoly<F>, InterpolationError> {
    let n = points.len();

    if n == 0 {
        return Ok(FieldPoly::new(vec![]));
    }

    if n == 1 {
        return Ok(FieldPoly::constant(points[0].1.clone()));
    }

    check_no_duplicate_x(points)?;

    let (xs, ys) = coordinates(points);

    // Denominators d[i] = Π_{j≠i}(x_i − x_j).
    let mut denoms: Vec<F> = Vec::with_capacity(n);
    for i in 0..n {
        let mut d = xs[0].one_like();
        for j in 0..n {
            if j != i {
                d = d * (xs[i].clone() - xs[j].clone());
            }
        }
        denoms.push(d);
    }

    let weights =
        batch_inverse(&denoms).expect("denominators are non-zero for distinct x-coordinates");

    let wy: Vec<F> = weights
        .into_iter()
        .zip(ys.iter())
        .map(|(w, y)| w * y.clone())
        .collect();

    // L(x) = Σ_i wy[i] · M(x) / (x − x_i) with M(x) = Π_i (x − x_i).

    let one = xs[0].one_like();
    let m = FieldPoly::from_roots(&xs);

    let zero_poly = FieldPoly::new(vec![]);
    let mut result: FieldPoly<F> = zero_poly;

    for i in 0..n {
        let linear = FieldPoly::new(vec![-xs[i].clone(), one.clone()]);
        // M(x) / (x - x_i) — exact division because x_i is a root of M.
        let (quotient, _rem) = m.div_rem_resolved(&linear);
        let mut term = quotient;
        term.scale_resolved(&wy[i]);
        result = result.add_resolved(&term, false);
    }

    Ok(result)
}

/// Lagrange interpolation via the **subproduct-tree** algorithm.
///
/// Given `n` distinct (x, y) pairs, returns the unique polynomial of degree
/// at most `n − 1` satisfying `L(x_i) = y_i`.
///
/// **Empty input** returns the zero polynomial. **Single point** `(x, y)`
/// returns the constant polynomial `y`.
///
/// # Algorithm
///
/// 1. Build `M(x) = Π_i (x − x_i)` via [`FieldPoly::from_roots`].
/// 2. Compute `M'(x)` via [`formal_derivative`].
/// 3. Evaluate `M'` at all `x_i` via [`FieldPoly::batch_evaluate`]; by the
///    product rule, `M'(x_i) = Π_{j ≠ i} (x_i − x_j)`.
/// 4. Compute barycentric weights `w_i = y_i / M'(x_i)` using
///    [`crate::field::batch_ops::batch_inverse`].
/// 5. Upward merge over the
///    [`build_subproduct_tree`](super::poly::build_subproduct_tree) nodes
///    from the leaves `[w_0, …, w_{n-1}]` with
///    `L_{left+right}(x) = L_left(x) · M_right(x) + L_right(x) · M_left(x)`.
///
/// # Errors
///
/// Returns [`InterpolationError::DuplicatePoint`] with the indices of the
/// first pair sharing an `x`-coordinate.
///
/// # Complexity
///
/// `O(n² log n)` field operations.
pub fn interpolate_fast<F: FiniteField>(
    points: &[(F, F)],
) -> Result<FieldPoly<F>, InterpolationError> {
    interpolate_fast_with_batch_eval(points, |poly, xs| poly.batch_evaluate(xs))
}

/// [`TwoAdicField`]-specialised sibling of [`interpolate_fast`].
///
/// Same contract as [`interpolate_fast`], with the `M'(x_i)` evaluation through
/// [`FieldPoly::batch_evaluate_two_adic`].
///
/// # Errors
///
/// Returns [`InterpolationError::DuplicatePoint`] with the indices of the
/// first pair sharing an `x`-coordinate.
///
/// # Complexity
///
/// `O(n² log n)` field operations.
pub fn interpolate_fast_two_adic<F: TwoAdicField>(
    points: &[(F, F)],
) -> Result<FieldPoly<F>, InterpolationError> {
    interpolate_fast_with_batch_eval(points, |poly, xs| poly.batch_evaluate_two_adic(xs))
}

/// Shared body of [`interpolate_fast`] and [`interpolate_fast_two_adic`];
/// `batch_eval` evaluates `M'` at the `x_i`.
fn interpolate_fast_with_batch_eval<F, E>(
    points: &[(F, F)],
    batch_eval: E,
) -> Result<FieldPoly<F>, InterpolationError>
where
    F: FiniteField,
    E: Fn(&FieldPoly<F>, &[F]) -> Vec<F>,
{
    let n = points.len();

    if n == 0 {
        return Ok(FieldPoly::new(vec![]));
    }

    if n == 1 {
        return Ok(FieldPoly::constant(points[0].1.clone()));
    }

    check_no_duplicate_x(points)?;

    let (xs, ys) = coordinates(points);

    let m_poly = FieldPoly::from_roots(&xs);
    let m_deriv = formal_derivative(&m_poly);

    // By the product rule, M'(x_i) = Π_{j≠i}(x_i − x_j).
    let m_prime_vals: Vec<F> = batch_eval(&m_deriv, &xs);

    // w_i = y_i / M'(x_i); M'(x_i) is non-zero for distinct x_i.
    let m_prime_invs =
        batch_inverse(&m_prime_vals).expect("M'(x_i) is non-zero for distinct evaluation points");

    let weights: Vec<F> = m_prime_invs
        .into_iter()
        .zip(ys.iter())
        .map(|(inv, y)| inv * y.clone())
        .collect();

    // Upward merge: leaves `L_i(x) = w_i`, then
    //   `L_{left ∪ right}(x) = L_left(x) · M_right(x) + L_right(x) · M_left(x)`.
    let tree = subproduct_tree(&xs, None);

    let mut cur_interp: Vec<FieldPoly<F>> = weights.into_iter().map(FieldPoly::constant).collect();

    // Bottom-up merge: iterate over every level except the root (the last).
    let tree_len = tree.len();
    for prods in tree.iter().take(tree_len - 1) {
        let next_len = prods.len().div_ceil(2);
        let mut next_interp: Vec<FieldPoly<F>> = Vec::with_capacity(next_len);

        let mut i = 0;
        while i + 1 < cur_interp.len() {
            let m_left = &prods[i];
            let m_right = &prods[i + 1];
            let l_left = &cur_interp[i];
            let l_right = &cur_interp[i + 1];
            let merged = l_left
                .mul_resolved(m_right)
                .add_resolved(&l_right.mul_resolved(m_left), false);
            next_interp.push(merged);
            i += 2;
        }
        if i < cur_interp.len() {
            // Odd carry-up: the lonely node has no sibling; carry through.
            next_interp.push(cur_interp[i].clone());
        }

        cur_interp = next_interp;
    }

    debug_assert_eq!(cur_interp.len(), 1);
    Ok(cur_interp.into_iter().next().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf2m::{Gf2mElement, Gf2mField};
    use crate::gfp::Fp;
    use proptest::prelude::*;

    type FP7 = Fp<7>;

    fn fp7(v: u64) -> FP7 {
        FP7::new(v)
    }

    fn gf16_field() -> Gf2mField {
        Gf2mField::new(4, 0b10011)
    }

    #[test]
    fn test_interpolate_barycentric_empty_returns_zero() {
        let pts: Vec<(FP7, FP7)> = vec![];
        let p = interpolate_barycentric(&pts).unwrap();
        assert!(p.is_zero());
    }

    #[test]
    fn test_interpolate_fast_empty_returns_zero() {
        let pts: Vec<(FP7, FP7)> = vec![];
        let p = interpolate_fast(&pts).unwrap();
        assert!(p.is_zero());
    }

    #[test]
    fn test_interpolate_barycentric_single_point_constant() {
        let pts = vec![(fp7(3), fp7(5))];
        let p = interpolate_barycentric(&pts).unwrap();
        assert_eq!(p.degree(), Some(0));
        assert_eq!(p.eval(&fp7(3)), fp7(5));
        assert_eq!(p.eval(&fp7(0)), fp7(5)); // constant polynomial
    }

    #[test]
    fn test_interpolate_fast_single_point_constant() {
        let pts = vec![(fp7(3), fp7(5))];
        let p = interpolate_fast(&pts).unwrap();
        assert_eq!(p.degree(), Some(0));
        assert_eq!(p.eval(&fp7(3)), fp7(5));
    }

    #[test]
    fn test_interpolate_barycentric_single_point_zero_y() {
        // y = 0 → constant zero polynomial
        let pts = vec![(fp7(4), fp7(0))];
        let p = interpolate_barycentric(&pts).unwrap();
        assert!(p.is_zero());
    }

    #[test]
    fn test_interpolate_barycentric_duplicate_x_returns_error() {
        let pts = vec![
            (fp7(1), fp7(2)),
            (fp7(3), fp7(4)),
            (fp7(1), fp7(6)), // duplicate x=1
        ];
        match interpolate_barycentric(&pts) {
            Err(InterpolationError::DuplicatePoint { index_a, index_b }) => {
                assert_eq!(index_a, 0);
                assert_eq!(index_b, 2);
            }
            Ok(_) => panic!("expected DuplicatePoint error"),
        }
    }

    #[test]
    fn test_interpolate_fast_duplicate_x_returns_error() {
        let pts = vec![
            (fp7(2), fp7(1)),
            (fp7(2), fp7(5)), // duplicate x=2
        ];
        match interpolate_fast(&pts) {
            Err(InterpolationError::DuplicatePoint { index_a, index_b }) => {
                assert_eq!(index_a, 0);
                assert_eq!(index_b, 1);
            }
            Ok(_) => panic!("expected DuplicatePoint error"),
        }
    }

    #[test]
    fn test_interpolation_error_display() {
        let err = InterpolationError::DuplicatePoint {
            index_a: 2,
            index_b: 5,
        };
        let s = format!("{err}");
        assert!(s.contains("2"));
        assert!(s.contains("5"));
        assert!(s.contains("duplicate"));
    }

    #[test]
    fn test_interpolate_barycentric_two_points_linear() {
        // Points: (0, 1), (1, 3). Linear through them: y = 2x + 1.
        let pts = vec![(fp7(0), fp7(1)), (fp7(1), fp7(3))];
        let p = interpolate_barycentric(&pts).unwrap();
        assert_eq!(p.degree(), Some(1));
        assert_eq!(p.eval(&fp7(0)), fp7(1));
        assert_eq!(p.eval(&fp7(1)), fp7(3));
    }

    #[test]
    fn test_interpolate_fast_two_points_linear() {
        let pts = vec![(fp7(0), fp7(1)), (fp7(1), fp7(3))];
        let p = interpolate_fast(&pts).unwrap();
        assert_eq!(p.degree(), Some(1));
        assert_eq!(p.eval(&fp7(0)), fp7(1));
        assert_eq!(p.eval(&fp7(1)), fp7(3));
    }

    #[test]
    fn test_interpolate_barycentric_round_trip_fp7_three_points() {
        let pts = vec![(fp7(0), fp7(4)), (fp7(1), fp7(2)), (fp7(3), fp7(5))];
        let p = interpolate_barycentric(&pts).unwrap();
        for (x, y) in &pts {
            assert_eq!(p.eval(x), *y, "eval at {x:?} should be {y:?}");
        }
    }

    #[test]
    fn test_interpolate_fast_round_trip_fp7_three_points() {
        let pts = vec![(fp7(0), fp7(4)), (fp7(1), fp7(2)), (fp7(3), fp7(5))];
        let p = interpolate_fast(&pts).unwrap();
        for (x, y) in &pts {
            assert_eq!(p.eval(x), *y, "eval at {x:?} should be {y:?}");
        }
    }

    #[test]
    fn test_interpolate_barycentric_agreement_fp7_three_points() {
        let pts = vec![(fp7(0), fp7(4)), (fp7(1), fp7(2)), (fp7(3), fp7(5))];
        let naive = interpolate_barycentric(&pts).unwrap();
        let fast = interpolate_fast(&pts).unwrap();
        assert_eq!(naive, fast);
    }

    #[test]
    fn test_formal_derivative_constant_is_zero() {
        let f = FieldPoly::constant(fp7(5));
        let df = formal_derivative(&f);
        assert!(df.is_zero());
    }

    #[test]
    fn test_formal_derivative_linear() {
        // d/dx (3x + 2) = 3
        let f = FieldPoly::new(vec![fp7(2), fp7(3)]);
        let df = formal_derivative(&f);
        assert_eq!(df.degree(), Some(0));
        assert_eq!(df.try_coeff(0), Some(&fp7(3)));
    }

    #[test]
    fn test_formal_derivative_quadratic() {
        // d/dx (x^2 + 3x + 2) = 2x + 3 over Fp<7>
        let f = FieldPoly::new(vec![fp7(2), fp7(3), fp7(1)]);
        let df = formal_derivative(&f);
        assert_eq!(df.degree(), Some(1));
        assert_eq!(df.try_coeff(0), Some(&fp7(3))); // 1 * 3 = 3
        assert_eq!(df.try_coeff(1), Some(&fp7(2))); // 2 * 1 = 2
    }

    #[test]
    fn test_formal_derivative_characteristic_two() {
        // Over GF(2^4): d/dx(x^2 + x + 1) = 2x + 1 = 0x + 1 = 1
        // (since char 2: coefficient 2 becomes 0)
        let field = gf16_field();
        let f = FieldPoly::new(vec![field.element(1), field.element(1), field.element(1)]);
        let df = formal_derivative(&f);
        assert_eq!(df.degree(), Some(0));
        assert_eq!(df.try_coeff(0), Some(&field.element(1)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]

        #[test]
        fn prop_interpolate_barycentric_round_trip_fp7(
            x_vals in prop::collection::hash_set(0u64..7, 1..7usize),
            y_vals in prop::collection::vec(0u64..7, 6..=6usize),
        ) {
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP7, FP7)> = xs.iter().zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (fp7(x), fp7(y)))
                .collect();
            let p = interpolate_barycentric(&points).unwrap();
            for (x, y) in &points {
                prop_assert_eq!(p.eval(x), *y);
            }
        }

        #[test]
        fn prop_interpolate_fast_round_trip_fp7(
            x_vals in prop::collection::hash_set(0u64..7, 1..7usize),
            y_vals in prop::collection::vec(0u64..7, 6..=6usize),
        ) {
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP7, FP7)> = xs.iter().zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (fp7(x), fp7(y)))
                .collect();
            let p = interpolate_fast(&points).unwrap();
            for (x, y) in &points {
                prop_assert_eq!(p.eval(x), *y);
            }
        }

        #[test]
        fn prop_interpolate_barycentric_agreement_fp7(
            x_vals in prop::collection::hash_set(0u64..7, 1..7usize),
            y_vals in prop::collection::vec(0u64..7, 6..=6usize),
        ) {
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP7, FP7)> = xs.iter().zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (fp7(x), fp7(y)))
                .collect();
            let naive = interpolate_barycentric(&points).unwrap();
            let fast = interpolate_fast(&points).unwrap();
            prop_assert_eq!(naive, fast);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn prop_interpolate_barycentric_round_trip_gf16(
            x_vals in prop::collection::hash_set(0u64..16, 1..9usize),
            y_vals in prop::collection::vec(0u64..16, 8..=8usize),
        ) {
            let field = gf16_field();
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(Gf2mElement, Gf2mElement)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (field.element(x), field.element(y)))
                .collect();
            let p = interpolate_barycentric(&points).unwrap();
            for (x, y) in &points {
                prop_assert_eq!(p.eval(x), y.clone());
            }
        }

        #[test]
        fn prop_interpolate_fast_round_trip_gf16(
            x_vals in prop::collection::hash_set(0u64..16, 1..9usize),
            y_vals in prop::collection::vec(0u64..16, 8..=8usize),
        ) {
            let field = gf16_field();
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(Gf2mElement, Gf2mElement)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (field.element(x), field.element(y)))
                .collect();
            let p = interpolate_fast(&points).unwrap();
            for (x, y) in &points {
                prop_assert_eq!(p.eval(x), y.clone());
            }
        }

        #[test]
        fn prop_interpolate_barycentric_agreement_gf16(
            x_vals in prop::collection::hash_set(0u64..16, 1..9usize),
            y_vals in prop::collection::vec(0u64..16, 8..=8usize),
        ) {
            let field = gf16_field();
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(Gf2mElement, Gf2mElement)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (field.element(x), field.element(y)))
                .collect();
            let naive = interpolate_barycentric(&points).unwrap();
            let fast = interpolate_fast(&points).unwrap();
            prop_assert_eq!(naive, fast);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        #[test]
        fn prop_interpolate_barycentric_agreement_fp65537_n32(
            x_vals in prop::collection::hash_set(1u64..65537, 1..33usize),
            y_vals in prop::collection::vec(0u64..65537, 32..=32usize),
        ) {
            type FP = Fp<65537>;
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP, FP)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (FP::new(x), FP::new(y)))
                .collect();
            let naive = interpolate_barycentric(&points).unwrap();
            let fast = interpolate_fast(&points).unwrap();
            prop_assert_eq!(naive, fast);
        }

        #[test]
        fn prop_interpolate_fast_two_adic_matches_fast_fp65537_n32(
            x_vals in prop::collection::hash_set(1u64..65537, 1..33usize),
            y_vals in prop::collection::vec(0u64..65537, 32..=32usize),
        ) {
            type FP = Fp<65537>;
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP, FP)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (FP::new(x), FP::new(y)))
                .collect();
            let fast = interpolate_fast(&points).unwrap();
            let fast_two_adic = interpolate_fast_two_adic(&points).unwrap();
            prop_assert_eq!(fast, fast_two_adic);
        }

        #[test]
        fn prop_interpolate_two_adic_matches_default_fp65537_n32(
            x_vals in prop::collection::hash_set(1u64..65537, 1..33usize),
            y_vals in prop::collection::vec(0u64..65537, 32..=32usize),
        ) {
            type FP = Fp<65537>;
            let xs: Vec<u64> = x_vals.into_iter().collect();
            let n = xs.len();
            let points: Vec<(FP, FP)> = xs.iter()
                .zip(y_vals.iter().take(n))
                .map(|(&x, &y)| (FP::new(x), FP::new(y)))
                .collect();
            let default = interpolate(&points).unwrap();
            let two_adic = interpolate_two_adic(&points).unwrap();
            prop_assert_eq!(default, two_adic);
        }
    }

    /// The default equals the barycentric and tree forms and costs the
    /// multiplications of the arm [`interpolate_route`] reports.
    #[test]
    fn test_interpolate_takes_the_reported_route() {
        use crate::field::batch_ops::{mul_count, reset_counters, OpCount};

        let run = |form: fn(&[(OpCount, OpCount)]) -> _, points: &[(OpCount, OpCount)]| {
            reset_counters();
            let result: Result<FieldPoly<OpCount>, InterpolationError> = form(points);
            (result, mul_count())
        };

        for n in [0u64, 1, 2, 3, 17, 64, 65] {
            let points: Vec<_> = (0..n)
                .map(|i| (OpCount::new(i + 1), OpCount::new(7 * i + 1)))
                .collect();
            let (result, muls) = run(interpolate, &points);
            let barycentric = run(interpolate_barycentric, &points);
            let tree = run(interpolate_fast, &points);
            assert_eq!(result, barycentric.0, "{n}");
            assert_eq!(result, tree.0, "{n}");

            let arm = match interpolate_route(points.len()) {
                InterpolateRoute::Barycentric => barycentric.1,
                InterpolateRoute::SubproductTree => {
                    assert_ne!(
                        barycentric.1, tree.1,
                        "the arms are indistinguishable at {n}"
                    );
                    tree.1
                }
            };
            assert_eq!(muls, arm, "{n}");
        }
    }

    #[test]
    fn test_interpolate_forms_report_duplicates_alike() {
        let mut points = vec![(fp7(1), fp7(2)), (fp7(3), fp7(4)), (fp7(1), fp7(6))];
        for _ in 0..2 {
            let expected = Err(InterpolationError::DuplicatePoint {
                index_a: 0,
                index_b: points.len() - 1,
            });
            assert_eq!(interpolate(&points), expected);
            assert_eq!(interpolate_barycentric(&points), expected);
            assert_eq!(interpolate_fast(&points), expected);
            points.remove(1);
        }
    }

    #[test]
    fn route_takes_the_tree_from_two_points() {
        assert_eq!(interpolate_route(0), InterpolateRoute::Barycentric);
        assert_eq!(interpolate_route(1), InterpolateRoute::Barycentric);
        for n in [2, 3, 15, 16, 17, 1 << 20] {
            assert_eq!(
                interpolate_route(n),
                InterpolateRoute::SubproductTree,
                "{n}"
            );
        }
    }

    #[test]
    fn test_interpolate_two_adic_routes_through_fast_two_adic_above_threshold() {
        type FP = Fp<65537>;
        // Well below SUBPRODUCT_THRESHOLD.
        let n = 20;
        let points: Vec<(FP, FP)> = (0..n as u64)
            .map(|i| (FP::new(i + 1), FP::new(((i * 7) % 65537) + 1)))
            .collect();

        let via_default = interpolate_two_adic(&points).unwrap();
        let via_fast_two_adic = interpolate_fast_two_adic(&points).unwrap();
        assert_eq!(via_default, via_fast_two_adic);

        for (x, y) in &points {
            assert_eq!(via_default.eval(x), *y);
        }
    }
}

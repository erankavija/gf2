//! Strassen–Winograd recursive matrix multiplication over a
//! [`FiniteField`] (`@/citation/DumasPernet2012` §1.4, algorithm 1.6):
//! 7 recursive half-size multiplies and 15 block additions per level.

use super::matrix::UpdateWorkspace;
use crate::field::matrix::FieldMatrix;
use crate::field::resources::mixed_slices;
use crate::field::{FieldVec, FiniteField};
use crate::reference::Routes;
use crate::tuning;

/// The selected arm of the [`gemm_winograd`] dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WinogradRoute {
    /// Use the classical blocked [`gemm`](crate::field::matrix::gemm) base case.
    Classical,
    /// Peel a Winograd level and continue through the recursive kernel.
    Winograd,
}

/// The rule that decides, at every recursion level, whether a product
/// peels a Winograd level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WinogradAdmission {
    /// The rule of [`gemm_winograd`]: peel when the half dimension `h`
    /// meets `h²·s ≥ L2/2` and the field's own product is not subcubic.
    Structural,
    /// Peel when `min(m, k, n) ≥ max(threshold, 2)`.
    MinDim(usize),
}

impl WinogradAdmission {
    /// Whether an `m × k` by `k × n` product with entries like `sample`
    /// peels a level.
    pub(crate) fn peels<F: FiniteField>(
        self,
        choice: Routes,
        sample: &F,
        (m, k, n): (usize, usize, usize),
    ) -> bool {
        let dim = m.min(k).min(n);
        match self {
            Self::MinDim(threshold) => dim >= threshold.max(2),
            Self::Structural => {
                let half = dim / 2;
                let quarter_bytes = half
                    .saturating_mul(half)
                    .saturating_mul(size_of::<F>())
                    .saturating_mul(2);
                half > 0
                    && quarter_bytes >= tuning::host_caches().l2
                    && !sample.gemm_capability_for(choice, m, k, n).subcubic
            }
        }
    }
}

/// Reports the arm the top level of [`gemm_winograd`] takes for `a · b`.
///
/// # Panics
///
/// Panics if `a.cols != b.rows`.
#[must_use]
pub fn winograd_route<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> WinogradRoute {
    route_at(Routes::AUTOMATIC, WinogradAdmission::Structural, a, b)
}

fn route_at<F: FiniteField>(
    choice: Routes,
    admission: WinogradAdmission,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> WinogradRoute {
    assert_eq!(
        a.cols(),
        b.rows(),
        "gemm_winograd: inner dimensions must match ({} vs {})",
        a.cols(),
        b.rows()
    );
    let (m, k) = a.shape();
    let n = b.cols();
    // `gemm` handles the zero witness of empty shapes.
    if m == 0 || k == 0 || n == 0 || !admission.peels(choice, &a.get(0, 0), (m, k, n)) {
        WinogradRoute::Classical
    } else {
        WinogradRoute::Winograd
    }
}

/// Strassen–Winograd matrix multiplication over an arbitrary
/// [`FiniteField`]: the `m × n` product of `a` (`m × k`) and `b`
/// (`k × n`).
///
/// Each recursion level peels one 7-multiply split when the half
/// dimension `h = min(m, k, n) / 2` meets `h²·s ≥ L2/2`, with `s` the
/// element size and `L2` the per-core L2 of
/// [`host_caches`](crate::tuning::host_caches), and the field's own whole
/// product takes no subcubic route at that shape
/// ([`GemmCapability::subcubic`](crate::field::panel_gemm::GemmCapability::subcubic)).
/// Otherwise the level goes to the classical blocked
/// [`gemm`](crate::field::matrix::gemm). Block sums are reduced field
/// elements, and the base case chunks its own delayed reduction. Odd
/// dimensions are padded with zeros to the next even value and the output
/// is sliced back. [`gemm_winograd_with_threshold`] sets the peel
/// dimension per call.
///
/// # Panics
///
/// Panics if `a.cols != b.rows`. Also panics (with the same contract as
/// [`gemm`](crate::field::matrix::gemm)) for the `(m, 0) × (0, n)` shape on runtime-context fields
/// when both factors carry empty storage and `F::zero_hint()` returns
/// `None`.
///
/// # Complexity
///
/// `O(n^log₂ 7) ≈ O(n^2.807)` field multiplications while levels peel,
/// classical `O(n³)` at the base case. The scratch held along one
/// recursion path is `O(n²)`.
pub fn gemm_winograd<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    gemm_winograd_entry(Routes::AUTOMATIC, a, b, WinogradAdmission::Structural).0
}

/// [`gemm_winograd`] that also returns the route its top level executed:
/// [`WinogradRoute::Classical`] when the product went to
/// [`gemm`](crate::field::matrix::gemm), [`WinogradRoute::Winograd`] when it
/// peeled a level.
///
/// # Panics
///
/// Same as [`gemm_winograd`].
#[cfg(any(test, feature = "test-support"))]
pub fn gemm_winograd_observed<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> (FieldMatrix<F>, WinogradRoute) {
    observe_dispatch(Routes::AUTOMATIC, a, b)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn observe_dispatch<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> (FieldMatrix<F>, WinogradRoute) {
    gemm_winograd_entry(routes, a, b, WinogradAdmission::Structural)
}

/// [`gemm_winograd`] with an explicit peel dimension in place of the
/// structural rule: every level peels while `min(m, k, n) ≥ max(threshold, 2)`,
/// and `usize::MAX` forces the classical path.
///
/// # Panics
///
/// Same as [`gemm_winograd`].
///
/// # Complexity
///
/// Same as [`gemm_winograd`].
pub fn gemm_winograd_with_threshold<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: usize,
) -> FieldMatrix<F> {
    gemm_winograd_with_threshold_dispatch(Routes::AUTOMATIC, a, b, threshold)
}

pub(crate) fn gemm_winograd_with_threshold_dispatch<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: usize,
) -> FieldMatrix<F> {
    gemm_winograd_entry(choice, a, b, WinogradAdmission::MinDim(threshold)).0
}

/// Resolves both factors before the first level asks an entry for its route.
fn gemm_winograd_entry<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    admission: WinogradAdmission,
) -> (FieldMatrix<F>, WinogradRoute) {
    let run = |a: &_, b: &_| gemm_winograd_inner(choice, a, b, admission, None);
    match mixed_slices([a.as_data_slice(), b.as_data_slice()]) {
        Some(w) => run(&a.rebind_like(w), &b.rebind_like(w)),
        None => run(a, b),
    }
}

/// The product of factors whose policies the caller resolved.
pub(super) fn gemm_winograd_with_workspace<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    admission: WinogradAdmission,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) -> FieldMatrix<F> {
    gemm_winograd_inner(choice, a, b, admission, work).0
}

/// Recursive Winograd kernel on resolved factors and the route it took at
/// this level.
fn gemm_winograd_inner<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    admission: WinogradAdmission,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) -> (FieldMatrix<F>, WinogradRoute) {
    if route_at(choice, admission, a, b) == WinogradRoute::Classical {
        let product = super::matrix::gemm_with_presentation(&choice, a, b, || {
            if a.is_empty() || b.is_empty() {
                super::matrix::gemm_native_with_workspace(&choice, a, b, work)
            } else {
                super::matrix::gemm_nonempty_resolved(choice, a, b, work)
            }
        });
        return (product, WinogradRoute::Classical);
    }
    let (m, k) = a.shape();
    let n = b.cols();

    debug_assert!(!a.is_empty() && !b.is_empty());
    let zero: F = a.get(0, 0).zero_like();

    // Pad odd dimensions up to the next even value.
    let m_even = m + (m & 1);
    let k_even = k + (k & 1);
    let n_even = n + (n & 1);

    let a_padded = pad_to(a, m_even, k_even, &zero);
    let b_padded = pad_to(b, k_even, n_even, &zero);

    let c_padded = winograd_step(choice, &a_padded, &b_padded, &zero, admission, work);

    let c = if (m_even, n_even) == (m, n) {
        c_padded
    } else {
        slice_to(&c_padded, m, n)
    };
    (c, WinogradRoute::Winograd)
}

#[cfg(test)]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static WINOGRAD_SPLITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One Winograd level: the S/T sums, seven recursive multiplies and the
/// U-assembly. Both inputs must have all-even dimensions.
fn winograd_step<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    zero: &F,
    admission: WinogradAdmission,
    mut work: Option<&mut UpdateWorkspace<'_, F>>,
) -> FieldMatrix<F> {
    #[cfg(test)]
    WINOGRAD_SPLITS.set(WINOGRAD_SPLITS.get() + 1);
    let (m, k) = a.shape();
    let n = b.cols();
    debug_assert_eq!(a.cols(), b.rows());
    debug_assert!(m.is_multiple_of(2) && k.is_multiple_of(2) && n.is_multiple_of(2));

    let mh = m / 2;
    let kh = k / 2;
    let nh = n / 2;

    let a11 = submatrix(a, 0, 0, mh, kh, zero);
    let a12 = submatrix(a, 0, kh, mh, kh, zero);
    let a21 = submatrix(a, mh, 0, mh, kh, zero);
    let a22 = submatrix(a, mh, kh, mh, kh, zero);

    let b11 = submatrix(b, 0, 0, kh, nh, zero);
    let b12 = submatrix(b, 0, nh, kh, nh, zero);
    let b21 = submatrix(b, kh, 0, kh, nh, zero);
    let b22 = submatrix(b, kh, nh, kh, nh, zero);

    // S, T, M and U follow `@/citation/DumasPernet2012` §1.4,
    // algorithm 1.6.
    let s1 = add_mats(&a21, &a22);
    let s2 = sub_mats(&s1, &a11);
    let s3 = sub_mats(&a11, &a21);
    let s4 = sub_mats(&a12, &s2);

    let t1 = sub_mats(&b12, &b11);
    let t2 = sub_mats(&b22, &t1);
    let t3 = sub_mats(&b22, &b12);
    let t4 = sub_mats(&t2, &b21);

    let m1 = gemm_winograd_inner(choice, &a11, &b11, admission, work.as_deref_mut()).0;
    let m2 = gemm_winograd_inner(choice, &a12, &b21, admission, work.as_deref_mut()).0;
    let m3 = gemm_winograd_inner(choice, &s4, &b22, admission, work.as_deref_mut()).0;
    let m4 = gemm_winograd_inner(choice, &a22, &t4, admission, work.as_deref_mut()).0;
    let m5 = gemm_winograd_inner(choice, &s1, &t1, admission, work.as_deref_mut()).0;
    let m6 = gemm_winograd_inner(choice, &s2, &t2, admission, work.as_deref_mut()).0;
    let m7 = gemm_winograd_inner(choice, &s3, &t3, admission, work).0;

    let c11 = add_mats(&m1, &m2);
    let u2 = add_mats(&m1, &m6);
    let u3 = add_mats(&u2, &m7);
    let u4 = add_mats(&u2, &m5);
    let c12 = add_mats(&u4, &m3);
    let c21 = sub_mats(&u3, &m4);
    let c22 = add_mats(&u3, &m5);

    assemble_quarters(&c11, &c12, &c21, &c22, zero)
}

/// Returns a freshly allocated `rows × cols` matrix that contains `src`
/// in its top-left corner, with the remaining cells set to `zero`.
fn pad_to<F: FiniteField>(
    src: &FieldMatrix<F>,
    rows: usize,
    cols: usize,
    zero: &F,
) -> FieldMatrix<F> {
    let (sr, sc) = src.shape();
    debug_assert!(sr <= rows && sc <= cols);
    if (sr, sc) == (rows, cols) {
        return src.clone();
    }
    let data = FieldVec::zeros_from(rows * cols, zero);
    let mut out = FieldMatrix::from_raw_parts(rows, cols, data);
    for r in 0..sr {
        for c in 0..sc {
            out.set(r, c, src.get_unchecked(r, c));
        }
    }
    out
}

/// Returns a freshly allocated `rows × cols` view of the top-left corner
/// of `src`.
fn slice_to<F: FiniteField>(src: &FieldMatrix<F>, rows: usize, cols: usize) -> FieldMatrix<F> {
    let (sr, sc) = src.shape();
    debug_assert!(rows <= sr && cols <= sc);
    if (rows, cols) == (sr, sc) {
        return src.clone();
    }
    let zero = src.get(0, 0).zero_like();
    let data = FieldVec::zeros_from(rows * cols, &zero);
    let mut out = FieldMatrix::from_raw_parts(rows, cols, data);
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, src.get_unchecked(r, c));
        }
    }
    out
}

/// Extracts a freshly allocated `rows × cols` sub-matrix at the given
/// offset. The recursion works on owned row-major storage, which keeps
/// the base-case gemm on contiguous operands.
fn submatrix<F: FiniteField>(
    src: &FieldMatrix<F>,
    row_off: usize,
    col_off: usize,
    rows: usize,
    cols: usize,
    zero: &F,
) -> FieldMatrix<F> {
    debug_assert!(row_off + rows <= src.rows());
    debug_assert!(col_off + cols <= src.cols());
    let data = FieldVec::zeros_from(rows * cols, zero);
    let mut out = FieldMatrix::from_raw_parts(rows, cols, data);
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, src.get_unchecked(row_off + r, col_off + c));
        }
    }
    out
}

/// Stitches four equally-sized quarter matrices into a single `(2·mh) ×
/// (2·nh)` matrix.
fn assemble_quarters<F: FiniteField>(
    c11: &FieldMatrix<F>,
    c12: &FieldMatrix<F>,
    c21: &FieldMatrix<F>,
    c22: &FieldMatrix<F>,
    zero: &F,
) -> FieldMatrix<F> {
    let (mh, nh) = c11.shape();
    debug_assert_eq!(c12.shape(), (mh, nh));
    debug_assert_eq!(c21.shape(), (mh, nh));
    debug_assert_eq!(c22.shape(), (mh, nh));
    let m = 2 * mh;
    let n = 2 * nh;
    let data = FieldVec::zeros_from(m * n, zero);
    let mut out = FieldMatrix::from_raw_parts(m, n, data);
    for r in 0..mh {
        for c in 0..nh {
            out.set(r, c, c11.get_unchecked(r, c));
            out.set(r, nh + c, c12.get_unchecked(r, c));
            out.set(mh + r, c, c21.get_unchecked(r, c));
            out.set(mh + r, nh + c, c22.get_unchecked(r, c));
        }
    }
    out
}

/// Elementwise `A + B` producing a fresh matrix.
fn add_mats<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    debug_assert_eq!(a.shape(), b.shape());
    let (rows, cols) = a.shape();
    let zero = a.get(0, 0).zero_like();
    let data = FieldVec::zeros_from(rows * cols, &zero);
    let mut out = FieldMatrix::from_raw_parts(rows, cols, data);
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, a.get_unchecked(r, c) + b.get_unchecked(r, c));
        }
    }
    out
}

/// Elementwise `A − B` producing a fresh matrix.
fn sub_mats<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    debug_assert_eq!(a.shape(), b.shape());
    let (rows, cols) = a.shape();
    let zero = a.get(0, 0).zero_like();
    let data = FieldVec::zeros_from(rows * cols, &zero);
    let mut out = FieldMatrix::from_raw_parts(rows, cols, data);
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, a.get_unchecked(r, c) - b.get_unchecked(r, c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::gemm;
    use crate::gf2m::Poly11b;
    use crate::gfp::Fp;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    use crate::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
    use rand::{Rng, SeedableRng};

    const TEST_THRESHOLD: usize = 128;

    #[test]
    fn runtime_policy_covers_all_winograd_quadrants() {
        use crate::field::resources::{
            take_table_observations,
            ResourcePolicy::{Prepare, Prohibit},
        };
        use crate::gf2m::Gf2mField;
        let f = Gf2mField::gf256().with_resources(Prepare);
        let last = f.clone().with_resources(Prohibit).element(3);
        let mut a = FieldMatrix::new(5, 5, f.element(3));
        let b = FieldMatrix::new(5, 5, f.element(7));
        let expected = gemm(&a, &b);
        a.set(4, 4, last.clone());
        take_table_observations();
        for (lhs, rhs) in [(&a, &b), (&b, &a)] {
            for (threshold, route) in [
                (Some(2), WinogradRoute::Winograd),
                (Some(usize::MAX), WinogradRoute::Classical),
                (None, WinogradRoute::Classical),
            ] {
                let admission = threshold.map_or(WinogradAdmission::Structural, |min| {
                    WinogradAdmission::MinDim(min)
                });
                assert_eq!(
                    gemm_winograd_entry(Routes::AUTOMATIC, lhs, rhs, admission).1,
                    route
                );
                let product = match threshold {
                    Some(min) => gemm_winograd_with_threshold(lhs, rhs, min),
                    None => gemm_winograd(lhs, rhs),
                };
                assert_eq!(product, expected);
                assert_eq!(take_table_observations(), Default::default());
                for v in product.as_data_slice() {
                    assert!(std::ptr::eq(v.field_id_cell(), last.field_id_cell()));
                }
            }
        }
    }

    #[test]
    fn test_winograd_below_threshold_fp_small() {
        let a = random_fp::<7>(10, 12, 0x01);
        let b = random_fp::<7>(12, 8, 0x02);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected);
    }

    #[test]
    fn test_winograd_at_threshold_fp() {
        let n = TEST_THRESHOLD;
        let a = random_fp::<65_521>(n, n, 0xA1);
        let b = random_fp::<65_521>(n, n, 0xA2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected);
    }

    #[test]
    fn test_winograd_above_threshold_fp() {
        let n = TEST_THRESHOLD + 2;
        let a = random_fp::<65_521>(n, n, 0xB1);
        let b = random_fp::<65_521>(n, n, 0xB2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected);
    }

    #[test]
    fn test_winograd_one_below_threshold_fp() {
        let n = TEST_THRESHOLD - 1;
        let a = random_fp::<65_521>(n, n, 0xC1);
        let b = random_fp::<65_521>(n, n, 0xC2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected);
    }

    #[test]
    fn test_winograd_odd_m_fp() {
        let n = TEST_THRESHOLD + 1; // odd m
        let k = TEST_THRESHOLD + 4;
        let nn = TEST_THRESHOLD + 4;
        let a = random_fp::<65_521>(n, k, 0xD1);
        let b = random_fp::<65_521>(k, nn, 0xD2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected, "odd m");
    }

    #[test]
    fn test_winograd_odd_k_fp() {
        let m = TEST_THRESHOLD + 4;
        let k = TEST_THRESHOLD + 1; // odd k
        let n = TEST_THRESHOLD + 4;
        let a = random_fp::<65_521>(m, k, 0xE1);
        let b = random_fp::<65_521>(k, n, 0xE2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected, "odd k");
    }

    #[test]
    fn test_winograd_odd_n_fp() {
        let m = TEST_THRESHOLD + 4;
        let k = TEST_THRESHOLD + 4;
        let n = TEST_THRESHOLD + 1; // odd n
        let a = random_fp::<65_521>(m, k, 0xF1);
        let b = random_fp::<65_521>(k, n, 0xF2);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected, "odd n");
    }

    #[test]
    fn test_winograd_all_odd_fp() {
        let m = TEST_THRESHOLD + 1;
        let k = TEST_THRESHOLD + 3;
        let n = TEST_THRESHOLD + 5;
        let a = random_fp::<65_521>(m, k, 0x11);
        let b = random_fp::<65_521>(k, n, 0x12);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected, "all three odd");
    }

    #[test]
    fn test_winograd_all_odd_gf2m8() {
        let m = TEST_THRESHOLD + 1;
        let k = TEST_THRESHOLD + 3;
        let n = TEST_THRESHOLD + 5;
        let a = random_gf2m_wide_1::<Poly11b>(m, k, 0x21);
        let b = random_gf2m_wide_1::<Poly11b>(k, n, 0x22);
        let expected = gemm(&a, &b);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got, expected, "gf2m8 all odd");
    }

    #[test]
    fn test_winograd_empty_outer() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 5);
        let b = FieldMatrix::<Fp<7>>::zeros(5, 3);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got.shape(), (0, 3));
    }

    #[test]
    fn test_winograd_empty_inner_const_field() {
        let a = FieldMatrix::<Fp<7>>::zeros(3, 0);
        let b = FieldMatrix::<Fp<7>>::zeros(0, 4);
        let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
        assert_eq!(got.shape(), (3, 4));
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(got.get(r, c), Fp::<7>::new(0));
            }
        }
    }

    #[test]
    fn test_pad_slice_roundtrip_preserves_values() {
        let n = TEST_THRESHOLD + 3;
        let a = random_fp::<65_521>(n, n, 0x31);
        let padded = pad_to(&a, n + 1, n + 1, &Fp::<65_521>::new(0));
        assert_eq!(padded.shape(), (n + 1, n + 1));
        for r in 0..n {
            for c in 0..n {
                assert_eq!(padded.get(r, c), a.get(r, c), "({}, {})", r, c);
            }
        }
        for r in 0..n {
            assert_eq!(padded.get(r, n), Fp::<65_521>::new(0));
        }
        for c in 0..=n {
            assert_eq!(padded.get(n, c), Fp::<65_521>::new(0));
        }
        let sliced = slice_to(&padded, n, n);
        assert_eq!(sliced, a);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4))]

        #[test]
        fn prop_winograd_matches_classical_fp7(
            m in 1usize..6,
            k in 1usize..6,
            n in 1usize..6,
            seed_a in 0u64..1024,
            seed_b in 0u64..1024,
        ) {
            let a = random_fp::<7>(m, k, seed_a);
            let b = random_fp::<7>(k, n, seed_b);
            let got = gemm_winograd_with_threshold(&a, &b, TEST_THRESHOLD);
            let expected = gemm(&a, &b);
            proptest::prop_assert_eq!(got, expected);
        }
    }

    /// `2^61 − 1`: `max_unreduced_additions` is 64, so the base-case dot
    /// chunks the inner dimension of every product with `k > 64`.
    const MERSENNE_61: u64 = (1 << 61) - 1;

    /// Splits of a full recursion from a power-of-two `n` down to the
    /// first dimension below `threshold`: `Σ 7^i` over the peeled levels.
    fn predicted_splits(n: usize, threshold: usize) -> usize {
        let (mut dim, mut level_calls, mut total) = (n, 1, 0);
        while dim >= threshold {
            total += level_calls;
            level_calls *= 7;
            dim /= 2;
        }
        total
    }

    #[test]
    fn test_winograd_recurses_near_2_61_beyond_32_inner() {
        let (n, threshold) = (64, 16);
        let a = random_fp::<MERSENNE_61>(n, n, 0x61A);
        let b = random_fp::<MERSENNE_61>(n, n, 0x61B);
        WINOGRAD_SPLITS.set(0);
        let (got, route) = gemm_winograd_inner(
            Routes::AUTOMATIC,
            &a,
            &b,
            WinogradAdmission::MinDim(threshold),
            None,
        );
        assert_eq!(route, WinogradRoute::Winograd);
        assert_eq!(WINOGRAD_SPLITS.get(), predicted_splits(n, threshold));
        assert_eq!(got, crate::field::matrix::tests::naive_gemm(&a, &b));
    }

    #[test]
    fn test_winograd_exact_near_2_61_odd_shapes() {
        // 67 → 34 → 17 → 9 peels three levels at threshold 16; every
        // level pads at least one odd dimension.
        let threshold = 16;
        for (m, k, n, seed) in [(67, 69, 71, 0x61C), (65, 129, 67, 0x61D)] {
            let a = random_fp::<MERSENNE_61>(m, k, seed);
            let b = random_fp::<MERSENNE_61>(k, n, seed ^ 0xFF);
            WINOGRAD_SPLITS.set(0);
            let got = gemm_winograd_with_threshold(&a, &b, threshold);
            assert!(
                WINOGRAD_SPLITS.get() >= 8,
                "({m}, {k}, {n}) peeled < 2 levels"
            );
            assert_eq!(
                got,
                crate::field::matrix::tests::naive_gemm(&a, &b),
                "({m}, {k}, {n})"
            );
        }
    }

    #[test]
    fn test_winograd_exact_near_2_61_all_p_minus_1() {
        // (p − 1)² ≡ 1, so every cell of the product is k mod p.
        let threshold = 16;
        let top = Fp::<MERSENNE_61>::new(MERSENNE_61 - 1);
        for (m, k, n) in [(64, 64, 64), (67, 133, 65)] {
            let a = FieldMatrix::new(m, k, top);
            let b = FieldMatrix::new(k, n, top);
            WINOGRAD_SPLITS.set(0);
            let got = gemm_winograd_with_threshold(&a, &b, threshold);
            assert!(
                WINOGRAD_SPLITS.get() >= 8,
                "({m}, {k}, {n}) peeled < 2 levels"
            );
            assert_eq!(
                got,
                FieldMatrix::new(m, n, Fp::<MERSENNE_61>::new(k as u64)),
                "({m}, {k}, {n})"
            );
        }
    }

    /// The smallest square order whose half `h` meets `h²·s ≥ L2/2` on this
    /// host for `s`-byte elements: 364 for `s = 8` and 1024 for `s = 1` on a
    /// 512 KiB L2.
    fn half_l2_order(element_bytes: usize) -> usize {
        let l2 = crate::tuning::host_caches().l2;
        let mut h = 1;
        while 2 * h * h * element_bytes < l2 {
            h += 1;
        }
        2 * h
    }

    const MERSENNE_31: u64 = (1 << 31) - 1;
    type M31 = Fp<MERSENNE_31>;
    type Byte = crate::gf2m::Gf256<crate::gf2m::Poly11d>;

    fn random_byte(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Byte> {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut m = FieldMatrix::<Byte>::zeros(rows, cols);
        for r in 0..rows {
            for c in 0..cols {
                m.set(r, c, Byte::new(rng.gen::<u8>()));
            }
        }
        m
    }

    #[cfg(feature = "simd")]
    fn top_route<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> WinogradRoute {
        gemm_winograd_observed(a, b).1
    }

    fn in_pool<R: Send>(workers: usize, run: impl FnOnce() -> R + Send) -> R {
        #[cfg(feature = "parallel")]
        return crate::compute::field::run_in_dedicated_parallel_pool(
            NonZeroUsize::new(workers),
            run,
        );
        #[cfg(not(feature = "parallel"))]
        {
            let _ = workers;
            run()
        }
    }

    #[cfg(feature = "simd")]
    fn one_worker<R: Send>(run: impl FnOnce() -> R + Send) -> R {
        in_pool(1, run)
    }

    #[test]
    fn eight_byte_elements_peel_from_the_half_l2_order() {
        let order = half_l2_order(size_of::<M31>());
        for (n, expected) in [
            (order - 2, WinogradRoute::Classical),
            (order - 1, WinogradRoute::Classical),
            (order, WinogradRoute::Winograd),
        ] {
            let a = random_fp::<MERSENNE_31>(n, n, 0x364 ^ n as u64);
            let b = random_fp::<MERSENNE_31>(n, n, 0x463 ^ n as u64);
            WINOGRAD_SPLITS.set(0);
            let (got, route) = gemm_winograd_observed(&a, &b);
            assert_eq!(route, expected, "n = {n}");
            // A half below the order is a classical leaf.
            let splits = usize::from(expected == WinogradRoute::Winograd);
            assert_eq!(WINOGRAD_SPLITS.get(), splits, "n = {n}");
            assert_eq!(got, gemm(&a, &b), "n = {n}");
        }
    }

    /// The bit-sliced Karatsuba schedule takes orders that are multiples of
    /// 64. It declines the byte blocking width rounded down to one (1024 on a
    /// 512 KiB L2) and takes its double.
    #[cfg(feature = "simd")]
    #[test]
    fn byte_elements_peel_below_the_bit_sliced_order_and_not_at_it() {
        let width = crate::gf2m::Gf256GemmBlocking::structural().width() / 64 * 64;
        one_worker(|| {
            let half_l2 = half_l2_order(1);
            let a = random_byte(width, width, 0x1024);
            let b = random_byte(width, width, 0x4201);
            let expected = if width >= half_l2 {
                WinogradRoute::Winograd
            } else {
                WinogradRoute::Classical
            };
            assert_eq!(top_route(&a, &b), expected, "n = {width}");
            let n = 2 * width;
            let a = random_byte(n, n, 0x2048);
            let b = random_byte(n, n, 0x8402);
            assert_eq!(top_route(&a, &b), WinogradRoute::Classical, "n = {n}");
        });
    }

    #[cfg(feature = "simd")]
    #[test]
    fn byte_shapes_off_the_bit_sliced_route_follow_the_half_l2_rule() {
        let width = crate::gf2m::Gf256GemmBlocking::structural().width();
        let n = 2 * width;
        let half_l2 = half_l2_order(1);
        one_worker(|| {
            for (m, k, cols) in [(n, n, n - 8), (n - 1, n - 1, n - 1), (n, n - 64, n)] {
                let a = random_byte(m, k, 0x5EED ^ (m * k) as u64);
                let b = random_byte(k, cols, 0xDEE5 ^ (k * cols) as u64);
                let expected = if m.min(k).min(cols) >= half_l2 {
                    WinogradRoute::Winograd
                } else {
                    WinogradRoute::Classical
                };
                let (got, route) = gemm_winograd_observed(&a, &b);
                assert_eq!(route, expected, "{m}x{k}x{cols}");
                assert_eq!(got, gemm(&a, &b), "{m}x{k}x{cols}");
            }
        });
    }

    #[test]
    fn byte_winograd_matches_classical_at_one_and_several_workers() {
        let width = crate::gf2m::Gf256GemmBlocking::structural().width();
        for workers in [1, 4] {
            in_pool(workers, || {
                for n in [width, 2 * width, 2 * width - 1] {
                    let a = random_byte(n, n, 0xB17E ^ n as u64);
                    let b = random_byte(n, n, 0xE71B ^ n as u64);
                    let classical = gemm_winograd_with_threshold(&a, &b, usize::MAX);
                    assert_eq!(
                        gemm_winograd(&a, &b),
                        classical,
                        "n = {n}, {workers} workers"
                    );
                }
            });
        }
    }

    #[test]
    fn test_explicit_threshold_bit_exact_fp7() {
        // Thresholds below 2 are floored at 2; `usize::MAX` forces the
        // classical path.
        let a = random_fp::<7>(6, 6, 0x41);
        let b = random_fp::<7>(6, 6, 0x42);
        let expected = gemm(&a, &b);
        crate::field::ple::EliminationWorkspace::with_local(|_, updates| {
            for threshold in [1usize, 2, 3, 4, 5, 6, 7, 8, usize::MAX] {
                for work in [None, Some(&mut *updates)] {
                    let admission = WinogradAdmission::MinDim(threshold);
                    let got =
                        gemm_winograd_with_workspace(Routes::AUTOMATIC, &a, &b, admission, work);
                    assert_eq!(got, expected, "threshold = {threshold}");
                }
            }
        });
    }
}

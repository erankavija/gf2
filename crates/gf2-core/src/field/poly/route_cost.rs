//! Operation counts of the polynomial routes on dense inputs. One field
//! multiplication, one addition or subtraction and one coefficient store each
//! count one.

use super::{BatchEvaluateRoute, DivRemAutoRoute, MulTwoAdicRoute};
use crate::tuning::PolynomialSelectors;

/// Number of halvings to reach one coefficient, rounding each half up.
fn clog2(n: usize) -> u32 {
    usize::BITS - n.saturating_sub(1).leading_zeros()
}

/// `mul_schoolbook_impl` multiplies, adds and stores once per coefficient
/// pair. Each split of `mul_karatsuba_raw` keeps three quarters of the pairs
/// and adds the operand sums and the recombination of one level of the longer
/// operand.
fn mul_dispatch_ops(a: usize, b: usize, kmin: usize) -> u128 {
    let (a, b) = (a.min(b), a.max(b));
    let pairs = a as u128 * b as u128;
    let lengths = a as u128 + b as u128;
    if a <= kmin {
        return pairs.saturating_mul(3).saturating_add(lengths);
    }
    // After L splits the shorter length is ceil(a / 2^L).
    let splits = clog2(a.div_ceil(kmin));
    let levels = splits + clog2(b.div_ceil(a));
    let leaves = 3u128
        .checked_pow(splits + 1)
        .and_then(|kept| pairs.checked_mul(kept))
        .map_or(u128::MAX, |scaled| scaled >> (2 * splits));
    leaves.saturating_add(4 * lengths * u128::from(levels))
}

/// `mul_ntt` runs three transforms whose butterflies multiply, add, subtract
/// and store twice. Per padded coefficient it also builds the twiddle tables,
/// multiplies pointwise and scales (`7`), and moves each coefficient once in
/// two paddings, three bit-reversal permutations and the truncation (`6`).
fn mul_ntt_ops(out_len: usize, two_adicity: u32) -> Option<u128> {
    let n = out_len.checked_next_power_of_two()?;
    let log = n.trailing_zeros();
    if log > two_adicity {
        return None;
    }
    let n = n as u128;
    Some(15 * n * u128::from(log) / 2 + 13 * n)
}

/// Counts the product selected by `mul_two_adic`, including Newton's products.
pub(super) fn mul_two_adic_ops(
    a: usize,
    b: usize,
    two_adicity: u32,
    profile: &PolynomialSelectors,
) -> (MulTwoAdicRoute, u128) {
    if a == 0 || b == 0 {
        return (MulTwoAdicRoute::Karatsuba, 0);
    }
    let dispatch = mul_dispatch_ops(a, b, profile.karatsuba_min_degree());
    let out = a.saturating_add(b - 1);
    if out <= profile.karatsuba_max_out_len() {
        return (MulTwoAdicRoute::Karatsuba, dispatch);
    }
    match mul_ntt_ops(out, two_adicity) {
        Some(ntt) if ntt < dispatch => (MulTwoAdicRoute::Ntt, ntt),
        _ => (MulTwoAdicRoute::Karatsuba, dispatch),
    }
}

/// `div_rem` copies the dividend, and each quotient term scales the leading
/// coefficient and multiplies, subtracts and stores once per divisor
/// coefficient.
fn div_long_ops(n: usize, m: usize) -> u128 {
    if n < m || m == 0 {
        return 0;
    }
    let q = (n - m + 1) as u128;
    q * (3 * m as u128 + 1) + n as u128 + q
}

/// Reversals, truncations and the final subtraction of `div_rem_fast`.
fn div_fast_linear_ops(n: usize, m: usize) -> u128 {
    3 * n as u128 + 2 * m as u128 + 6 * (n - m + 1) as u128
}

/// The quotient and remainder products of `div_rem_fast`, then two products
/// and the linear updates of each `invert_series` step. `n >= m >= 1`. The
/// count stops at the first partial sum that reaches `limit`.
fn div_fast_ops(n: usize, m: usize, limit: u128, product: impl Fn(usize, usize) -> u128) -> u128 {
    let q = n - m + 1;
    let mut ops = div_fast_linear_ops(n, m)
        .saturating_add(product(q, q))
        .saturating_add(product(m, q));
    let mut p: usize = 1;
    while p < q && ops < limit {
        let t = p.saturating_mul(2).min(q);
        ops = ops
            .saturating_add(product(m.min(t), p))
            .saturating_add(product(p, t))
            .saturating_add(6 * t as u128);
        p = t;
    }
    ops
}

/// Counts the division selected by `div_rem_auto`.
pub(super) fn div_rem_auto_ops(
    n: usize,
    m: usize,
    two_adicity: u32,
    profile: &PolynomialSelectors,
) -> (DivRemAutoRoute, u128) {
    let long = div_long_ops(n, m);
    // The linear work of Newton division alone exceeds a short long division,
    // which spares the tree's small nodes the product counts.
    if n >= m && m >= profile.div_rem_fast_min_len().max(1) && div_fast_linear_ops(n, m) < long {
        let fast = div_fast_ops(n, m, long, |a, b| {
            mul_two_adic_ops(a, b, two_adicity, profile).1
        });
        if fast < long {
            return (DivRemAutoRoute::Fast, fast);
        }
    }
    (DivRemAutoRoute::Schoolbook, long)
}

/// `eval_batch` multiplies, adds and stores once per coefficient and point.
fn horner_ops(n: usize, k: usize) -> u128 {
    (n as u128 * k as u128).saturating_mul(3)
}

/// One tree over `k <= n` points, or over all points of the zero polynomial:
/// linear factors and child products in `subproduct_tree`, plus the top-down
/// reductions, grouped by level. A remainder shorter than its node is copied.
/// The count stops at the first level whose partial sum reaches `limit`.
fn single_tree_ops(
    n: usize,
    k: usize,
    kmin: usize,
    limit: u128,
    reduce: &impl Fn(usize, usize) -> u128,
) -> u128 {
    let mut ops = 2 * k as u128;
    let mut nodes = 1u128;
    let mut rem = n;
    let mut s = k;
    while s > 0 && ops < limit {
        let reduction = if rem > s {
            reduce(rem, s + 1)
        } else {
            rem as u128
        };
        ops = ops.saturating_add(nodes.saturating_mul(reduction));
        if s == 1 {
            break;
        }
        let child = s.div_ceil(2);
        let product = mul_dispatch_ops(child + 1, child + 1, kmin);
        ops = ops.saturating_add(nodes.saturating_mul(product));
        rem = rem.min(s);
        s = child;
        nodes *= 2;
    }
    ops
}

/// `batch_evaluate_subproduct_with_reduce` builds one tree per group of at
/// most `n` points. The count is exact below `limit`.
fn tree_ops(
    n: usize,
    k: usize,
    kmin: usize,
    limit: u128,
    reduce: impl Fn(usize, usize) -> u128,
) -> u128 {
    if k <= n || n == 0 {
        return single_tree_ops(n, k, kmin, limit, &reduce);
    }
    let full = single_tree_ops(n, n, kmin, limit, &reduce);
    let tail = single_tree_ops(n, k % n, kmin, limit, &reduce);
    full.saturating_mul((k / n) as u128).saturating_add(tail)
}

/// Compares Horner with a tree using long or two-adic reductions.
pub(super) fn batch_route(
    n: usize,
    k: usize,
    two_adicity: Option<u32>,
    profile: &PolynomialSelectors,
) -> BatchEvaluateRoute {
    if n.min(k) < profile.subproduct_min_len() {
        return BatchEvaluateRoute::Horner;
    }
    let horner = horner_ops(n, k);
    let tree = tree_ops(
        n,
        k,
        profile.karatsuba_min_degree(),
        horner,
        |a, b| match two_adicity {
            None => div_long_ops(a, b),
            Some(log) => div_rem_auto_ops(a, b, log, profile).1,
        },
    );
    if tree < horner {
        BatchEvaluateRoute::SubproductTree
    } else {
        BatchEvaluateRoute::Horner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tuning::CoreSelectors;

    #[test]
    fn counts_include_padding_and_partial_newton_steps() {
        let profile = &CoreSelectors::CONSERVATIVE.polynomial;
        let product = |a, b| mul_two_adic_ops(a, b, 16, profile).1;
        assert_eq!(product(0, usize::MAX), 0);
        assert_eq!(product(1, 1), 5);
        assert_eq!(mul_ntt_ops(1, 0), Some(13));
        assert_eq!(mul_ntt_ops(64, 6), Some(3712));
        assert_eq!(mul_ntt_ops(65, 6), None);
        assert_eq!(mul_dispatch_ops(33, 300, 32), 28935);
        assert_eq!(div_long_ops(2049, 2048), 14341);
        assert_eq!(div_fast_ops(700, 300, u128::MAX, product), 507586);
        assert!(div_fast_ops(700, 300, 1000, product) >= 1000);
        assert_eq!(tree_ops(0, 0, 32, u128::MAX, div_long_ops), 0);
        assert_eq!(tree_ops(65, 65, 32, u128::MAX, div_long_ops), 27642);
        assert!(tree_ops(65, 65, 32, 1000, div_long_ops) >= 1000);
        // One tree per group of at most `n` points.
        let tree = |k| tree_ops(64, k, 32, u128::MAX, div_long_ops);
        assert_eq!(tree(200), 3 * tree(64) + tree(8));
    }

    #[test]
    fn counts_saturate_at_the_largest_lengths() {
        let max = usize::MAX;
        assert_eq!(mul_dispatch_ops(max, max, 32), u128::MAX);
        assert_eq!(mul_dispatch_ops(max, max, max), u128::MAX);
        assert_eq!(mul_ntt_ops(max, 64), None);
        assert_eq!(horner_ops(max, max), u128::MAX);
        assert_eq!(tree_ops(max, max, 32, u128::MAX, div_long_ops), u128::MAX);
        assert_eq!(
            div_fast_ops(max, 1, u128::MAX, |a, b| mul_dispatch_ops(a, b, max)),
            u128::MAX
        );
        assert_eq!(
            div_rem_auto_ops(0, 0, 16, &CoreSelectors::CONSERVATIVE.polynomial).1,
            0
        );
    }
}

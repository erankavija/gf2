use super::{BitPoly, BitPolyThresholds};
use std::mem::swap;

type Pair = (BitPoly, BitPoly);

/// Rows map the original pair to two consecutive Euclidean remainders.
struct Matrix {
    top: Pair,
    bottom: Pair,
}

impl Matrix {
    fn identity() -> Self {
        Self {
            top: (BitPoly::one(), BitPoly::zero()),
            bottom: (BitPoly::zero(), BitPoly::one()),
        }
    }

    fn apply(&self, a: &BitPoly, b: &BitPoly) -> Pair {
        let dot = |(s, t): &Pair| (s * a) + (t * b);
        (dot(&self.top), dot(&self.bottom))
    }

    /// Left multiplication by the Euclidean step `[[0, 1], [1, q]]`.
    fn step(&mut self, q: &BitPoly) {
        self.top.0 = &self.top.0 + &(q * &self.bottom.0);
        self.top.1 = &self.top.1 + &(q * &self.bottom.1);
        swap(&mut self.top, &mut self.bottom);
    }

    fn compose(&self, rhs: &Self) -> Self {
        let (a, c) = self.apply(&rhs.top.0, &rhs.bottom.0);
        let (b, d) = self.apply(&rhs.top.1, &rhs.bottom.1);
        Self {
            top: (a, b),
            bottom: (c, d),
        }
    }
}

/// Stops at the first Euclidean remainder with at most `stop` bits. Updating
/// the rows during leading-term cancellation avoids materializing quotients.
fn schoolbook(
    mut a: BitPoly,
    mut b: BitPoly,
    stop: usize,
    mut rows: Option<&mut Matrix>,
) -> BitPoly {
    while b.bits() > stop {
        a.cancel_terms(&b, |shift| {
            if let Some(m) = rows.as_deref_mut() {
                m.top.0.xor_shifted(&m.bottom.0, shift);
                m.top.1.xor_shifted(&m.bottom.1, shift);
            }
        });
        swap(&mut a, &mut b);
        if let Some(m) = rows.as_deref_mut() {
            swap(&mut m.top, &mut m.bottom);
        }
    }
    a
}

/// For deg(a) > deg(b), returns the Euclidean prefix ending at the first
/// pair with deg(second) < m = ceil(deg(a)/2).
fn half_gcd(a: &BitPoly, b: &BitPoly, limits: BitPolyThresholds) -> Matrix {
    let m = a.bits() / 2;
    if b.bits() <= m {
        return Matrix::identity();
    }
    if a.words.len() <= limits.gcd_words {
        let mut rows = Matrix::identity();
        schoolbook(a.clone(), b.clone(), m, Some(&mut rows));
        return rows;
    }
    // The high halves determine the initial quotients. Applying that prefix
    // to the full pair restores the low coefficients before the middle step.
    let mut first = half_gcd(&a.high(m), &b.high(m), limits);
    let (c, d) = first.apply(a, b);
    if d.bits() <= m {
        return first;
    }
    let (q, e) = c.div_rem_with(&d, limits);
    first.step(&q);
    if e.bits() <= m {
        return first;
    }
    // Discard k low bits so the second recursion's degree midpoint lifts to m.
    let k = 2 * m - d.degree().unwrap();
    half_gcd(&d.high(k), &e.high(k), limits).compose(&first)
}

impl BitPoly {
    /// The monic gcd, or zero for two zeros, in O(M(n) log(n + 1)) word
    /// operations at fixed cutoffs. Accepts either operand order.
    pub fn gcd(&self, other: &Self) -> Self {
        self.gcd_with(other, BitPolyThresholds::default())
    }

    /// Gcd under caller-supplied cutoffs. Euclid costs O(n²) at n words.
    /// The half-gcd recurrence costs O(M(n) log(n + 1)) with fixed cutoffs.
    pub fn gcd_with(&self, other: &Self, thresholds: BitPolyThresholds) -> Self {
        self.euclid(other, thresholds, false).0
    }

    /// Returns `(g, s, t)` with `s*self + t*other = g`, the monic gcd.
    /// Two zero inputs give `(0, 1, 0)`. Costs O(M(n) log(n + 1)) word
    /// operations with fixed cutoffs.
    pub fn extended_gcd(&self, other: &Self) -> (Self, Self, Self) {
        self.extended_gcd_with(other, BitPolyThresholds::default())
    }

    /// Extended gcd with caller-supplied cutoffs and the same complexity
    /// as [`Self::gcd_with`]. Accepts zero operands.
    pub fn extended_gcd_with(
        &self,
        other: &Self,
        thresholds: BitPolyThresholds,
    ) -> (Self, Self, Self) {
        let (g, rows) = self.euclid(other, thresholds, true);
        let (s, t) = rows.expect("extended gcd tracks both rows").top;
        (g, s, t)
    }

    fn euclid(
        &self,
        other: &Self,
        limits: BitPolyThresholds,
        extended: bool,
    ) -> (Self, Option<Matrix>) {
        let (mut a, mut b) = (self.coefficients(), other.coefficients());
        let mut rows = extended.then(Matrix::identity);
        while !b.is_zero() {
            if a.words.len().max(b.words.len()) <= limits.gcd_words {
                let g = schoolbook(a, b, 0, rows.as_mut());
                return (g, rows);
            }
            if a.bits() > b.bits() && b.bits() > a.bits() / 2 {
                let prefix = half_gcd(&a, &b, limits);
                (a, b) = prefix.apply(&a, &b);
                rows = rows.map(|rows| prefix.compose(&rows));
                if b.is_zero() {
                    break;
                }
            }
            let (q, r) = a.div_rem_with(&b, limits);
            (a, b) = (b, r);
            if let Some(m) = &mut rows {
                m.step(&q);
            }
        }
        (a, rows)
    }
}

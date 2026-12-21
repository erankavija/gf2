//! Shared polynomial arithmetic cases over a prime field `GF(p)`, `p < 2^32`,
//! as canonical `u64` residues, constant term first and trimmed.
//!
//! The cases depend only on [`FieldSpec`], so every field, and the comparator
//! fixture of `poly-oracle-compare` under `experiments/`, draws the same
//! deterministic inventory. A field whose transform limit is at most
//! `2^STRUCTURED_MAX_LOG2` also receives structured cases at its limit and
//! one past it, built from sparse factors so that the oracle product costs
//! time linear in the output.

#![allow(dead_code)]

use std::collections::BTreeSet;

#[path = "poly_oracle.rs"]
pub mod oracle;

/// Largest transform exponent that receives structured boundary cases.
pub const STRUCTURED_MAX_LOG2: u32 = 16;

/// The field parameters the inventory depends on.
#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    /// The prime modulus.
    pub p: u64,
    /// `log2` of the longest radix-2 transform the field supports, if any.
    pub transform_log2: Option<u32>,
}

impl FieldSpec {
    /// The transform length `2^t` when it receives structured cases.
    pub fn structured_limit(&self) -> Option<usize> {
        self.transform_log2
            .filter(|&t| (2..=STRUCTURED_MAX_LOG2).contains(&t))
            .map(|t| 1usize << t)
    }

    fn rng(&self, stream: u64) -> Rng {
        Rng(self.p ^ stream.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }
}

/// SplitMix64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn residue(&mut self, p: u64) -> u64 {
        self.next() % p
    }

    pub fn nonzero(&mut self, p: u64) -> u64 {
        1 + self.next() % (p - 1)
    }

    /// A polynomial of exactly `len` coefficients.
    pub fn poly(&mut self, p: u64, len: usize) -> Vec<u64> {
        let mut v: Vec<u64> = (0..len).map(|_| self.residue(p)).collect();
        if let Some(last) = v.last_mut() {
            *last = 1 + *last % (p - 1);
        }
        v
    }

    /// `count` points including zero and, from three points on, a repeat.
    pub fn points(&mut self, p: u64, count: usize) -> Vec<u64> {
        let mut v: Vec<u64> = (0..count).map(|_| self.residue(p)).collect();
        if count >= 1 {
            v[0] = 0;
        }
        if count >= 3 {
            v[count - 1] = v[1];
        }
        v
    }

    /// `count` pairwise distinct points.
    pub fn distinct_points(&mut self, p: u64, count: usize) -> Vec<u64> {
        let mut seen = BTreeSet::new();
        let mut v = Vec::with_capacity(count);
        while v.len() < count {
            let x = self.residue(p);
            if seen.insert(x) {
                v.push(x);
            }
        }
        v
    }

    /// An `n × n` row-major matrix.
    pub fn matrix(&mut self, p: u64, n: usize) -> Vec<Vec<u64>> {
        (0..n)
            .map(|_| (0..n).map(|_| self.residue(p)).collect())
            .collect()
    }
}

/// `x^{len-1}·c + x^{len/2}·c' + c''`: three non-zero terms.
fn sparse(rng: &mut Rng, p: u64, len: usize) -> Vec<u64> {
    let mut v = vec![0; len];
    v[0] = rng.nonzero(p);
    v[len / 2] = rng.nonzero(p);
    v[len - 1] = rng.nonzero(p);
    v
}

/// Factors `(a, b)` of a structured product of output length `out`:
/// `a` sparse of length `out / 2 + 1`, `b` dense.
fn structured_factors(rng: &mut Rng, p: u64, out: usize) -> (Vec<u64>, Vec<u64>) {
    let a_len = out / 2 + 1;
    (sparse(rng, p, a_len), rng.poly(p, out + 1 - a_len))
}

pub struct ProductCase {
    pub name: String,
    pub a: Vec<u64>,
    pub b: Vec<u64>,
}

impl ProductCase {
    pub fn out_len(&self) -> usize {
        if self.a.is_empty() || self.b.is_empty() {
            0
        } else {
            self.a.len() + self.b.len() - 1
        }
    }
}

pub struct DivisionCase {
    pub name: String,
    pub dividend: Vec<u64>,
    pub divisor: Vec<u64>,
}

pub struct EvaluationCase {
    pub name: String,
    pub poly: Vec<u64>,
    pub points: Vec<u64>,
}

pub struct InterpolationCase {
    pub name: String,
    pub poly: Vec<u64>,
    pub xs: Vec<u64>,
}

pub struct SeriesCase {
    pub name: String,
    pub f: Vec<u64>,
    pub k: usize,
}

pub struct ProductListCase {
    pub name: String,
    pub factors: Vec<Vec<u64>>,
}

/// Lengths `(a, b)` with output `out`, balanced.
fn split(out: usize) -> (usize, usize) {
    let a = (out / 2).max(1);
    (a, out + 1 - a)
}

/// Dense products: zero, constant, rectangular, near-square, and both sides
/// of each transform padding boundary `2^k` for `k < PADDING_MIN_LOG2`.
/// [`padding_product`] covers the boundaries from `PADDING_MIN_LOG2` on.
pub fn products(spec: FieldSpec) -> Vec<ProductCase> {
    let p = spec.p;
    let mut rng = spec.rng(1);
    let mut shapes: Vec<(String, usize, usize)> = [
        (0, 0),
        (0, 5),
        (5, 0),
        (1, 1),
        (1, 50),
        (50, 1),
        (2, 257),
        (257, 2),
        (17, 1000),
        (1000, 17),
        (33, 129),
        (100, 2000),
        (31, 31),
        (32, 32),
        (33, 33),
        (34, 34),
    ]
    .into_iter()
    .map(|(a, b)| (format!("dense {a}x{b}"), a, b))
    .collect();
    for k in 1..=11 {
        for out in [1usize << k, (1 << k) + 1] {
            let (a, b) = split(out);
            shapes.push((format!("padding out={out}"), a, b));
        }
    }
    shapes
        .into_iter()
        .map(|(name, a, b)| ProductCase {
            name,
            a: rng.poly(p, a),
            b: rng.poly(p, b),
        })
        .collect()
}

/// Smallest padding exponent served by [`padding_product`].
pub const PADDING_MIN_LOG2: u32 = 12;

/// Largest padding exponent the fast test tier runs; larger exponents up to
/// the field's transform limit run in the slow tier.
pub const PADDING_FAST_MAX_LOG2: u32 = 19;

/// A dense polynomial of length `out − 1` times a linear one: the product
/// has length `out`, and the oracle and every generic route cost time linear
/// in it. Only the transform routes pad to `out.next_power_of_two()`.
pub fn padding_product(spec: FieldSpec, out: usize) -> ProductCase {
    let mut rng = spec.rng(12 ^ out as u64);
    ProductCase {
        name: format!("padding out={out}"),
        a: rng.poly(spec.p, out - 1),
        b: rng.poly(spec.p, 2),
    }
}

/// Exponents `k` in `range` within the field's transform limit, whose
/// boundaries `2^k` and `2^k + 1` [`padding_product`] covers.
pub fn padding_exponents(
    spec: FieldSpec,
    range: std::ops::RangeInclusive<u32>,
) -> impl Iterator<Item = u32> {
    let limit = spec.transform_log2.unwrap_or(0);
    (*range.start()).max(PADDING_MIN_LOG2)..=(*range.end()).min(limit)
}

/// Sparse-by-dense products whose output fills the structured transform
/// limit and exceeds it by one.
pub fn structured_products(spec: FieldSpec) -> Vec<ProductCase> {
    let Some(n) = spec.structured_limit() else {
        return Vec::new();
    };
    let mut rng = spec.rng(2);
    [n, n + 1]
        .into_iter()
        .map(|out| {
            let (a, b) = structured_factors(&mut rng, spec.p, out);
            ProductCase {
                name: format!("structured out={out}"),
                a,
                b,
            }
        })
        .collect()
}

/// Products of several factors and root lists for `from_roots`.
pub fn product_lists(spec: FieldSpec) -> Vec<ProductListCase> {
    let p = spec.p;
    let mut rng = spec.rng(3);
    [vec![7], vec![3, 4], vec![1, 0, 9], vec![40, 3, 1, 65, 2]]
        .into_iter()
        .map(|lens: Vec<usize>| ProductListCase {
            name: format!("factors {lens:?}"),
            factors: lens.iter().map(|&l| rng.poly(p, l)).collect(),
        })
        .collect()
}

/// Root lists for `from_roots` and the subproduct tree, with repeats.
pub fn root_lists(spec: FieldSpec) -> Vec<Vec<u64>> {
    let mut rng = spec.rng(4);
    [1, 2, 3, 33, 200]
        .into_iter()
        .map(|n| rng.points(spec.p, n))
        .collect()
}

/// Division cases: zero, constant and shorter dividends, constant divisors,
/// quotients of lengths one and two, general shapes across transform padding
/// boundaries and an exact quotient.
pub fn divisions(spec: FieldSpec) -> Vec<DivisionCase> {
    let p = spec.p;
    let mut rng = spec.rng(5);
    let mut shapes: Vec<(String, usize, usize)> = [
        (0, 3),
        (1, 3),
        (5, 10),
        (1, 1),
        (50, 1),
        (100, 10),
        (257, 128),
        (129, 65),
        (1025, 513),
        (4097, 2049),
        (5000, 2500),
        (3000, 100),
    ]
    .into_iter()
    .map(|(n, m)| (format!("dense {n}/{m}"), n, m))
    .collect();
    for m in [1, 2, 3, 17, 128, 129, 2047, 2048, 2049] {
        shapes.push((format!("quotient length 1, divisor {m}"), m, m));
        shapes.push((format!("quotient length 2, divisor {m}"), m + 1, m));
    }
    let mut cases: Vec<DivisionCase> = shapes
        .into_iter()
        .map(|(name, n, m)| DivisionCase {
            name,
            dividend: rng.poly(p, n),
            divisor: rng.poly(p, m),
        })
        .collect();
    let q = rng.poly(p, 300);
    let divisor = rng.poly(p, 200);
    cases.push(DivisionCase {
        name: "exact 499/200".into(),
        dividend: oracle::mul(p, &q, &divisor),
        divisor,
    });
    cases
}

/// Divisions at the structured transform limit and one past it: a
/// sparse-by-dense product plus a remainder over a short divisor, and a
/// dense dividend over a divisor one or two shorter.
pub fn structured_divisions(spec: FieldSpec) -> Vec<DivisionCase> {
    let Some(n) = spec.structured_limit() else {
        return Vec::new();
    };
    let p = spec.p;
    let mut rng = spec.rng(6);
    let mut cases = Vec::new();
    for out in [n, n + 1] {
        let (a, b) = structured_factors(&mut rng, p, out);
        let remainder = rng.poly(p, 3);
        cases.push(DivisionCase {
            name: format!("structured {out}/4"),
            dividend: oracle::add(p, &oracle::mul(p, &a, &b), &remainder),
            divisor: rng.poly(p, 4),
        });
        cases.push(DivisionCase {
            name: format!("structured {out}/{}", out - 1),
            dividend: rng.poly(p, out),
            divisor: rng.poly(p, out - 1),
        });
    }
    cases
}

/// Evaluation cases: empty and constant inputs and swapped point and
/// coefficient counts.
pub fn evaluations(spec: FieldSpec) -> Vec<EvaluationCase> {
    let p = spec.p;
    let mut rng = spec.rng(7);
    [
        (0, 5),
        (1, 5),
        (5, 0),
        (1, 0),
        (10, 1),
        (64, 3),
        (300, 17),
        (17, 300),
        (4096, 1000),
        (1000, 4096),
        (4096, 4096),
    ]
    .into_iter()
    .map(|(n, k)| EvaluationCase {
        name: format!("{n} coefficients at {k} points"),
        poly: rng.poly(p, n),
        points: rng.points(p, k),
    })
    .collect()
}

/// Evaluation of structured products at the structured transform limit and
/// one past it.
pub fn structured_evaluations(spec: FieldSpec) -> Vec<EvaluationCase> {
    let mut rng = spec.rng(8);
    structured_products(spec)
        .into_iter()
        .map(|c| EvaluationCase {
            name: c.name,
            poly: oracle::mul(spec.p, &c.a, &c.b),
            points: rng.points(spec.p, 8),
        })
        .collect()
}

/// Interpolation round trips: `poly` has fewer coefficients than `xs` has
/// distinct points.
pub fn interpolations(spec: FieldSpec) -> Vec<InterpolationCase> {
    let p = spec.p;
    let mut rng = spec.rng(9);
    [
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 3),
        (15, 15),
        (16, 16),
        (17, 17),
        (32, 64),
        (64, 64),
        (200, 200),
    ]
    .into_iter()
    .map(|(len, n)| InterpolationCase {
        name: format!("{len} coefficients through {n} points"),
        poly: rng.poly(p, len),
        xs: rng.distinct_points(p, n),
    })
    .collect()
}

/// Power-series inverses modulo `x^k`, `f(0) ≠ 0`.
pub fn series(spec: FieldSpec) -> Vec<SeriesCase> {
    let p = spec.p;
    let mut rng = spec.rng(10);
    let mut cases = Vec::new();
    for len in [1, 2, 3, 50] {
        for k in [0, 1, 2, 64, 65, 129, 1000] {
            let mut f = rng.poly(p, len);
            f[0] = rng.nonzero(p);
            cases.push(SeriesCase {
                name: format!("{len} coefficients mod x^{k}"),
                f,
                k,
            });
        }
    }
    cases
}

/// Series inverses of sparse polynomials to the structured transform limit
/// and one past it.
pub fn structured_series(spec: FieldSpec) -> Vec<SeriesCase> {
    let Some(n) = spec.structured_limit() else {
        return Vec::new();
    };
    let mut rng = spec.rng(11);
    [n, n + 1]
        .into_iter()
        .map(|k| SeriesCase {
            name: format!("sparse mod x^{k}"),
            f: sparse(&mut rng, spec.p, 5),
            k,
        })
        .collect()
}

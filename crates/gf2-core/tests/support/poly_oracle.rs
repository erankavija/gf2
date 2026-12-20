//! Test-only arithmetic oracle for polynomials over a prime field `GF(p)` with
//! `p < 2^32`.
//!
//! A polynomial is a `&[u64]` of canonical residues, constant term first, with
//! no trailing zero. The oracle uses only integer arithmetic: products are
//! integer convolutions reduced modulo `p` once per coefficient, division is
//! long division with an extended-Euclid inverse of the leading coefficient,
//! and evaluation is Horner's rule on integers. It shares no code with
//! `gf2_core::field::poly`, and `poly-oracle-compare` under `experiments/`
//! checks it against FLINT and NTL.

#![allow(dead_code)]

/// Strips trailing zero coefficients.
pub fn trim(mut coeffs: Vec<u64>) -> Vec<u64> {
    while coeffs.last() == Some(&0) {
        coeffs.pop();
    }
    coeffs
}

/// `a · b mod p`.
///
/// The outer loop runs over the operand with fewer non-zero coefficients and
/// skips its zeros, so a product with a sparse factor costs time linear in
/// the output length.
pub fn mul(p: u64, a: &[u64], b: &[u64]) -> Vec<u64> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let weight = |v: &[u64]| v.iter().filter(|&&c| c != 0).count();
    let (sparse, dense) = if weight(a) <= weight(b) {
        (a, b)
    } else {
        (b, a)
    };
    // Each term is below 2^64 and at most 2^20 terms meet in a slot.
    let mut acc = vec![0u128; a.len() + b.len() - 1];
    for (i, &s) in sparse.iter().enumerate() {
        if s == 0 {
            continue;
        }
        for (j, &d) in dense.iter().enumerate() {
            acc[i + j] += u128::from(s) * u128::from(d);
        }
    }
    trim(
        acc.into_iter()
            .map(|c| (c % u128::from(p)) as u64)
            .collect(),
    )
}

/// `(a + b) mod p`, coefficient-wise.
pub fn add(p: u64, a: &[u64], b: &[u64]) -> Vec<u64> {
    let n = a.len().max(b.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    trim((0..n).map(|i| (at(a, i) + at(b, i)) % p).collect())
}

/// The inverse of `a` modulo the prime `p` by the extended Euclidean
/// algorithm.
///
/// # Panics
///
/// Panics if `a ≡ 0 (mod p)`.
pub fn inv(p: u64, a: u64) -> u64 {
    let (mut r0, mut r1) = (i128::from(p), i128::from(a % p));
    let (mut s0, mut s1) = (0i128, 1i128);
    assert!(r1 != 0, "oracle: zero has no inverse modulo {p}");
    while r1 != 0 {
        let q = r0 / r1;
        (r0, r1) = (r1, r0 - q * r1);
        (s0, s1) = (s1, s0 - q * s1);
    }
    s0.rem_euclid(i128::from(p)) as u64
}

/// Quotient and remainder of `a` by `b` over `GF(p)` by long division.
///
/// # Panics
///
/// Panics if `b` is the zero polynomial.
pub fn div_rem(p: u64, a: &[u64], b: &[u64]) -> (Vec<u64>, Vec<u64>) {
    assert!(!b.is_empty(), "oracle: division by the zero polynomial");
    if a.len() < b.len() {
        return (Vec::new(), a.to_vec());
    }
    let lead_inv = inv(p, *b.last().unwrap());
    let mut r = a.to_vec();
    let mut q = vec![0u64; a.len() - b.len() + 1];
    for shift in (0..q.len()).rev() {
        let top = r[shift + b.len() - 1];
        if top == 0 {
            continue;
        }
        let c = (u128::from(top) * u128::from(lead_inv) % u128::from(p)) as u64;
        q[shift] = c;
        for (k, &bk) in b.iter().enumerate() {
            let sub = (u128::from(c) * u128::from(bk) % u128::from(p)) as u64;
            r[shift + k] = (r[shift + k] + p - sub) % p;
        }
    }
    r.truncate(b.len() - 1);
    (trim(q), trim(r))
}

/// `f(x) mod p` by Horner's rule.
pub fn horner(p: u64, f: &[u64], x: u64) -> u64 {
    f.iter().rev().fold(0u64, |acc, &c| {
        ((u128::from(acc) * u128::from(x) + u128::from(c)) % u128::from(p)) as u64
    })
}

/// `f(A) mod p` for a square row-major matrix `A` by Horner's rule on
/// integer matrices.
pub fn horner_matrix(p: u64, f: &[u64], a: &[Vec<u64>]) -> Vec<Vec<u64>> {
    let n = a.len();
    let mut acc = vec![vec![0u64; n]; n];
    for &c in f.iter().rev() {
        let mut next = vec![vec![0u64; n]; n];
        for (i, row) in next.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                let dot: u128 = (0..n)
                    .map(|k| u128::from(acc[i][k]) * u128::from(a[k][j]))
                    .sum();
                *cell = (dot % u128::from(p)) as u64;
            }
            row[i] = (row[i] + c) % p;
        }
        acc = next;
    }
    acc
}

/// `∏ (x − r)` over `roots`.
pub fn from_roots(p: u64, roots: &[u64]) -> Vec<u64> {
    roots
        .iter()
        .fold(vec![1], |acc, &r| mul(p, &acc, &[(p - r % p) % p, 1]))
}

/// The first `len` coefficients of `f`, trimmed.
pub fn truncate(f: &[u64], len: usize) -> Vec<u64> {
    trim(f[..f.len().min(len)].to_vec())
}

/// The cyclic convolution of `a` and `b` modulo `x^n − 1`.
pub fn cyclic_mul(p: u64, a: &[u64], b: &[u64], n: usize) -> Vec<u64> {
    let mut folded = vec![0u64; n];
    for (i, c) in mul(p, a, b).into_iter().enumerate() {
        folded[i % n] = (folded[i % n] + c) % p;
    }
    trim(folded)
}

//! Lights Out nullities on the $n \times n$ grid. Pressing a cell toggles it and
//! its orthogonal neighbours, so a board is solvable iff it lies in the column
//! space of $A + I$ over GF(2), with $A$ the grid adjacency matrix; the
//! nullity $d_n = \dim\ker(A + I)$ says $2^{-d_n}$ of all boards are solvable.
//!
//! The example computes $d_n$ by a packed polynomial gcd, checks it by
//! elimination throughout the sweep, and checks Boyles, "Resolution to Sutner's Conjecture"
//! (arXiv:2202.09878):
//! - Sutner's formula $d_n = \deg\gcd(f_{n+1}(x), f_{n+1}(x+1))$ over the
//!   Fibonacci polynomials $f_0 = 0$, $f_1 = 1$, $f_n = x f_{n-1} + f_{n-2}$;
//! - Theorems 3.1 and 4.1, $d_{2n+1} = 2 d_n + \delta_n$ with $\delta_n = 2$
//!   iff $3 \mid n + 1$, else $0$;
//! - Conjecture 5.1, $d_{2 \cdot 3^k - 1} = 2$, open, on the instances up
//!   to `--max-side`;
//! - Conjecture 5.2, $d_{a^k - 1} = d_{a - 1}$ for odd $a$ not divisible by
//!   21, on the instances up to `--max-side`. The conjecture is false: by
//!   Sutner's formula $d_{56} = 0$ but $d_{57^2 - 1} = d_{3248} = 36$, which
//!   the example confirms, and which OEIS A159257 also lists.
//!
//! `--sweep-side` (default 64) bounds the sides of the full sweep and the
//! theorem checks; `--max-side` (default 64) bounds the conjecture instances.
//! Elimination costs $O(n^6 / 64)$ word operations on side $n$.

use gf2_core::alg::rref::rref;
use gf2_core::{BitMatrix, BitPoly};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// $\dim\ker(A + I)$ for the $n \times n$ grid.
fn nullity(n: usize) -> usize {
    let mut m = BitMatrix::zeros(n * n, n * n);
    for r in 0..n {
        for c in 0..n {
            let cell = r * n + c;
            m.set(cell, cell, true);
            if r > 0 {
                m.set(cell, cell - n, true);
            }
            if r + 1 < n {
                m.set(cell, cell + n, true);
            }
            if c > 0 {
                m.set(cell, cell - 1, true);
            }
            if c + 1 < n {
                m.set(cell, cell + 1, true);
            }
        }
    }
    n * n - rref(&m, false).rank
}

/// Sutner's formula for one side. In f_(n+1), the coefficient at n - 2j is
/// binomial(n - j, j). It is odd exactly when j + (n - 2j) has no binary carry.
fn sutner(n: usize) -> usize {
    let mut words = vec![0; n / 64 + 1];
    for j in 0..=n / 2 {
        let exponent = n - 2 * j;
        if j & exponent == 0 {
            words[exponent / 64] |= 1 << (exponent % 64);
        }
    }
    let f = BitPoly::from_words(words);
    f.gcd(&f.translate_one()).degree().unwrap()
}

fn ensure(holds: bool, claim: String) -> Result<()> {
    if holds {
        Ok(())
    } else {
        Err(claim.into())
    }
}

/// Checks elimination for each swept side and the conjectures at their sampled sides.
pub fn run(sweep_side: usize, max_side: usize) -> Result<()> {
    let mut d = BTreeMap::new();
    for n in 1..=sweep_side {
        let rank_nullity = nullity(n);
        let formula = sutner(n);
        ensure(
            rank_nullity == formula,
            format!("d_{n} = {rank_nullity} disagrees with Sutner's formula {formula}"),
        )?;
        d.insert(n, formula);
    }
    let row: Vec<String> = (1..=sweep_side.min(40))
        .map(|n| d[&n].to_string())
        .collect();
    println!("d_1..: {}", row.join(" "));
    println!("elimination matches Sutner's gcd formula for n = 1..={sweep_side}");

    for n in (1..).take_while(|n| 2 * n < sweep_side) {
        let delta = if (n + 1) % 3 == 0 { 2 } else { 0 };
        ensure(
            d[&(2 * n + 1)] == 2 * d[&n] + delta,
            format!("Theorem 3.1/4.1 fails at n = {n}"),
        )?;
    }
    println!("Theorems 3.1 and 4.1 hold for 2n + 1 <= {sweep_side}");

    let mut by_formula = |n| *d.entry(n).or_insert_with(|| sutner(n));
    let mut checked = Vec::new();
    for n in (1..)
        .map(|k| 2 * 3usize.pow(k) - 1)
        .take_while(|&n| n <= max_side)
    {
        ensure(
            by_formula(n) == 2,
            format!("Conjecture 5.1 fails at n = {n}"),
        )?;
        checked.push(n.to_string());
    }
    println!("Conjecture 5.1 (d = 2) holds at n = {}", checked.join(", "));

    let mut checked = Vec::new();
    for a in (3..).step_by(2).take_while(|&a| a * a - 1 <= max_side) {
        if a % 21 == 0 {
            continue;
        }
        let base = by_formula(a - 1);
        for n in (2..).map(|k| a.pow(k) - 1).take_while(|&n| n <= max_side) {
            ensure(
                by_formula(n) == base,
                format!("Conjecture 5.2 fails at a = {a}, n = {n}"),
            )?;
            checked.push(format!("d_{n} = d_{} = {base}", a - 1));
        }
    }
    println!(
        "Conjecture 5.2 agrees on n <= {max_side}: {}",
        checked.join(", ")
    );

    let (base, square) = (sutner(56), sutner(3248));
    ensure(
        base == 0 && square == 36,
        format!("expected d_56 = 0 and d_3248 = 36, got {base} and {square}"),
    )?;
    println!("Conjecture 5.2 fails at a = 57: d_56 = {base}, d_3248 = {square}");
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut sweep_side, mut max_side) = (64, 64);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--sweep-side" => {
                sweep_side = args
                    .next()
                    .ok_or("--sweep-side requires a value")?
                    .parse()?
            }
            "--max-side" => max_side = args.next().ok_or("--max-side requires a value")?.parse()?,
            _ => return Err(format!("unknown flag {flag}").into()),
        }
    }
    run(sweep_side, max_side)
}

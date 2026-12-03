//! Lights Out nullities on the $n \times n$ grid. Pressing a cell toggles it and
//! its orthogonal neighbours, so a board is solvable iff it lies in the column
//! space of $A + I$ over GF(2), with $A$ the grid adjacency matrix; the
//! nullity $d_n = \dim\ker(A + I)$ says $2^{-d_n}$ of all boards are solvable.
//!
//! The example computes $d_n$ by elimination on the $n^2 \times n^2$ matrix and
//! checks it against Boyles, "Resolution to Sutner's Conjecture"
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
use gf2_core::field::poly::FieldPoly;
use gf2_core::field::ConstField;
use gf2_core::gfp::Fp;
use gf2_core::BitMatrix;
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type F2 = Fp<2>;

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

/// The pairs $(f_{n+1}(x), f_{n+1}(x+1))$ for $n = 0, 1, \ldots$
fn fibonacci_pairs() -> impl Iterator<Item = (FieldPoly<F2>, FieldPoly<F2>)> {
    let one = FieldPoly::constant(F2::one());
    let x = FieldPoly::monomial(F2::one(), 1);
    let x1 = x.clone() + &one;
    let (mut f, mut f_next) = (FieldPoly::zero_like(&F2::one()), one.clone());
    let (mut g, mut g_next) = (f.clone(), one);
    std::iter::from_fn(move || {
        let pair = (f_next.clone(), g_next.clone());
        (f, f_next) = (f_next.clone(), x.clone() * &f_next + &f);
        (g, g_next) = (g_next.clone(), x1.clone() * &g_next + &g);
        Some(pair)
    })
}

fn gcd_degree((f, g): (FieldPoly<F2>, FieldPoly<F2>)) -> usize {
    FieldPoly::gcd(&f, &g).degree().unwrap_or(0)
}

/// Sutner's $\deg\gcd(f_{n+1}(x), f_{n+1}(x+1))$ for every $n <$ `count`.
fn sutner(count: usize) -> Vec<usize> {
    fibonacci_pairs().take(count).map(gcd_degree).collect()
}

/// Sutner's formula at one $n$.
fn sutner_at(n: usize) -> usize {
    gcd_degree(fibonacci_pairs().nth(n).expect("the pairs never end"))
}

fn ensure(holds: bool, claim: String) -> Result<()> {
    if holds {
        Ok(())
    } else {
        Err(claim.into())
    }
}

/// $d_n$ by elimination, memoized and checked against Sutner's formula when
/// `formula` reaches $n$.
fn nullity_checked(d: &mut BTreeMap<usize, usize>, formula: &[usize], n: usize) -> Result<usize> {
    if let Some(&v) = d.get(&n) {
        return Ok(v);
    }
    let v = nullity(n);
    ensure(
        v == formula[n],
        format!("d_{n} = {v} disagrees with Sutner's formula {}", formula[n]),
    )?;
    d.insert(n, v);
    Ok(v)
}

pub fn run(sweep_side: usize, max_side: usize) -> Result<()> {
    let formula = sutner(max_side.max(sweep_side) + 1);
    let mut d = BTreeMap::new();
    let by_elimination = |d: &mut BTreeMap<usize, usize>, n| nullity_checked(d, &formula, n);

    for n in 1..=sweep_side {
        by_elimination(&mut d, n)?;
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

    let mut checked = Vec::new();
    for n in (1..)
        .map(|k| 2 * 3usize.pow(k) - 1)
        .take_while(|&n| n <= max_side)
    {
        ensure(
            by_elimination(&mut d, n)? == 2,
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
        let base = by_elimination(&mut d, a - 1)?;
        for n in (2..).map(|k| a.pow(k) - 1).take_while(|&n| n <= max_side) {
            ensure(
                by_elimination(&mut d, n)? == base,
                format!("Conjecture 5.2 fails at a = {a}, n = {n}"),
            )?;
            checked.push(format!("d_{n} = d_{} = {base}", a - 1));
        }
    }
    println!(
        "Conjecture 5.2 agrees on n <= {max_side}: {}",
        checked.join(", ")
    );

    let (base, square) = (sutner_at(56), sutner_at(3248));
    ensure(
        base == 0 && square == 36,
        format!("expected d_56 = 0 and d_3248 = 36, got {base} and {square}"),
    )?;
    println!("Conjecture 5.2 fails at a = 57: d_56 = {base}, d_3248 = {square}");
    Ok(())
}

pub fn main() -> Result<()> {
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

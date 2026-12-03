use std::fs;
use std::io::{self, BufRead};
use std::path::PathBuf;

use experiments_common::Sha256Digest;
use gf2_core::BitPoly;
use num_bigint::BigUint;
use rayon::prelude::*;
use serde::Serialize;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[derive(Serialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub(crate) enum Sweep {
    CheckBfile {
        path: PathBuf,
        min_side: usize,
        max_side: usize,
    },
    #[serde(rename = "conjecture-5-1")]
    Conjecture51 {
        min_k: u32,
        max_k: u32,
    },
    Powers {
        min_base: usize,
        max_base: usize,
        cube_max_side: usize,
    },
    Primes {
        min_prime: usize,
        max_prime: usize,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Results {
    Bfile {
        input_sha256: Sha256Digest,
        rows: Vec<BfileRow>,
        mismatches: Vec<usize>,
    },
    Conjecture {
        rows: Vec<ConjectureRow>,
        counterexamples: Vec<u32>,
    },
    Powers {
        rows: Vec<PowerRow>,
        square_mismatches: Vec<usize>,
        cube_mismatches: Vec<usize>,
    },
    Primes {
        rows: Vec<PrimeRow>,
        counterexamples: Vec<usize>,
    },
}

#[derive(Serialize)]
pub(crate) struct BfileRow {
    n: usize,
    expected: usize,
    actual: usize,
}

#[derive(Serialize)]
struct GridValue {
    n: usize,
    nullity: usize,
}

impl GridValue {
    fn compute(n: usize) -> Self {
        Self {
            n,
            nullity: nullity(n),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ConjectureRow {
    k: u32,
    #[serde(flatten)]
    value: GridValue,
}

#[derive(Serialize)]
pub(crate) struct PowerRow {
    a: usize,
    divisible_by_21: bool,
    base: GridValue,
    square: GridValue,
    cube: Option<GridValue>,
}

#[derive(Serialize)]
pub(crate) struct PrimeRow {
    p: usize,
    wieferich: bool,
    base: GridValue,
    square: GridValue,
}

impl Sweep {
    pub(crate) fn evaluate(&self) -> io::Result<Results> {
        match *self {
            Self::CheckBfile {
                ref path,
                min_side,
                max_side,
            } => {
                valid_range(1, min_side, max_side)?;
                let input = fs::read(path)?;
                let input_sha256 = Sha256Digest::of(&input);
                let rows: Vec<_> = bfile_rows(input.as_slice(), min_side, max_side)?
                    .into_par_iter()
                    .map(|(n, expected)| BfileRow {
                        n,
                        expected,
                        actual: nullity(n),
                    })
                    .collect();
                let mismatches = rows
                    .iter()
                    .filter(|row| row.expected != row.actual)
                    .map(|row| row.n)
                    .collect();
                Ok(Results::Bfile {
                    input_sha256,
                    rows,
                    mismatches,
                })
            }
            Self::Conjecture51 { min_k, max_k } => {
                valid_range(1, min_k, max_k)?;
                let cases = (min_k..=max_k)
                    .map(|k| {
                        3usize
                            .checked_pow(k)
                            .and_then(|power| power.checked_mul(2))
                            .map(|size| (k, size - 1))
                            .ok_or_else(|| invalid_input(format!("side for k = {k} exceeds usize")))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let rows: Vec<_> = cases
                    .into_par_iter()
                    .map(|(k, n)| ConjectureRow {
                        k,
                        value: GridValue::compute(n),
                    })
                    .collect();
                let counterexamples = rows
                    .iter()
                    .filter(|row| row.value.nullity != 2)
                    .map(|row| row.k)
                    .collect();
                Ok(Results::Conjecture {
                    rows,
                    counterexamples,
                })
            }
            Self::Powers {
                min_base,
                max_base,
                cube_max_side,
            } => {
                valid_range(1, min_base, max_base)?;
                check_square_bound(max_base)?;
                let cases: Vec<_> = ((min_base | 1)..=max_base).step_by(2).collect();
                let rows: Vec<_> = cases
                    .into_par_iter()
                    .map(|a| PowerRow {
                        a,
                        divisible_by_21: a.is_multiple_of(21),
                        base: GridValue::compute(a - 1),
                        square: GridValue::compute(a * a - 1),
                        cube: a
                            .checked_pow(3)
                            .map(|power| power - 1)
                            .filter(|&n| n <= cube_max_side)
                            .map(GridValue::compute),
                    })
                    .collect();
                let square_mismatches = rows
                    .iter()
                    .filter(|row| row.base.nullity != row.square.nullity)
                    .map(|row| row.a)
                    .collect();
                let cube_mismatches = rows
                    .iter()
                    .filter(|row| {
                        row.cube
                            .as_ref()
                            .is_some_and(|cube| row.base.nullity != cube.nullity)
                    })
                    .map(|row| row.a)
                    .collect();
                Ok(Results::Powers {
                    rows,
                    square_mismatches,
                    cube_mismatches,
                })
            }
            Self::Primes {
                min_prime,
                max_prime,
            } => {
                valid_range(2, min_prime, max_prime)?;
                check_square_bound(max_prime)?;
                let primes: Vec<_> = (min_prime..=max_prime)
                    .filter(|&p| (2..=p.isqrt()).all(|d| !p.is_multiple_of(d)))
                    .collect();
                let rows: Vec<_> = primes
                    .into_par_iter()
                    .map(|p| PrimeRow {
                        p,
                        wieferich: is_wieferich(p),
                        base: GridValue::compute(p - 1),
                        square: GridValue::compute(p * p - 1),
                    })
                    .collect();
                let counterexamples = rows
                    .iter()
                    .filter(|row| !row.wieferich && row.base.nullity != row.square.nullity)
                    .map(|row| row.p)
                    .collect();
                Ok(Results::Primes {
                    rows,
                    counterexamples,
                })
            }
        }
    }
}

fn invalid_input(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn valid_range<T: Ord + std::fmt::Display>(first: T, min: T, max: T) -> io::Result<()> {
    if min < first || min > max {
        return Err(invalid_input(format!(
            "invalid range {min}..={max}; expected {first} <= minimum <= maximum"
        )));
    }
    Ok(())
}

fn check_square_bound(max: usize) -> io::Result<()> {
    max.checked_mul(max)
        .ok_or_else(|| invalid_input(format!("square of {max} exceeds usize")))?;
    Ok(())
}

fn bfile_rows(input: impl BufRead, min: usize, max: usize) -> io::Result<Vec<(usize, usize)>> {
    let invalid_data = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut rows = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        let data = line.split('#').next().unwrap_or_default();
        let mut fields = data.split_whitespace();
        let Some(side) = fields.next() else {
            continue;
        };
        let (Ok(n), Some(Ok(expected)), None) = (
            side.parse::<usize>(),
            fields.next().map(str::parse::<usize>),
            fields.next(),
        ) else {
            return Err(invalid_data(format!("invalid b-file row {}", index + 1)));
        };
        if (min..=max).contains(&n) {
            if Some(n) != min.checked_add(rows.len()) {
                return Err(invalid_data(format!(
                    "expected b-file side {} at row {}, found {n}",
                    min.saturating_add(rows.len()),
                    index + 1
                )));
            }
            rows.push((n, expected));
        }
    }
    if rows.last().map(|&(n, _)| n) != Some(max) {
        return Err(invalid_data(format!(
            "b-file is missing side {} in {min}..={max}",
            min + rows.len()
        )));
    }
    Ok(rows)
}

fn nullity(n: usize) -> usize {
    let mut words = vec![0; n / 64 + 1];
    // In f_(n+1), binomial(n-j, j) is odd iff adding j and n-2j has no carries.
    for j in 0..=n / 2 {
        let exponent = n - 2 * j;
        if j & exponent == 0 {
            words[exponent / 64] |= 1 << (exponent % 64);
        }
    }
    let f = BitPoly::from_words(words);
    f.gcd(&f.translate_one())
        .degree()
        .expect("the gcd of monic polynomials is nonzero")
}

fn is_wieferich(p: usize) -> bool {
    let p = BigUint::from(p);
    let one = BigUint::from(1u8);
    BigUint::from(2u8).modpow(&(&p - &one), &(&p * &p)) == one
}

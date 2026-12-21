//! Gcd and extended gcd of dense, independently seeded binary polynomials,
//! and the irreducibility test of trinomials. The paired NTL comparisons for
//! @/issue/17981ce0 and @/issue/9a8426f9 use the single-cell modes.

use criterion::{BenchmarkId, Criterion};
use gf2_core::rng::splitmix64;
use gf2_core::BitPoly;
use std::hint::black_box;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Instant;

fn polynomial(degree: usize, mut seed: u64) -> BitPoly {
    let mut words: Vec<_> = (0..=degree / 64).map(|_| splitmix64(&mut seed)).collect();
    let lead = 1u64 << (degree % 64);
    let last = words.last_mut().unwrap();
    *last = (*last & (lead - 1)) | lead;
    BitPoly::from_words(words)
}

fn gcd(c: &mut Criterion) {
    let mut group = c.benchmark_group("bitpoly");
    group.sample_size(10);
    for degree in [10_000, 100_000, 1_000_000] {
        let a = polynomial(degree, 0x19b3870c);
        let b = polynomial(degree, 0xf1b0);
        group.bench_function(BenchmarkId::new("gcd", degree), |bench| {
            bench.iter(|| black_box(&a).gcd(black_box(&b)));
        });
        group.bench_function(BenchmarkId::new("extended_gcd", degree), |bench| {
            bench.iter(|| black_box(&a).extended_gcd(black_box(&b)));
        });
    }
    group.finish();
}

#[derive(Clone, Copy)]
enum Operation {
    Gcd,
    ExtendedGcd,
    IsIrreducible,
}

impl Operation {
    fn parse(token: &str) -> Option<Self> {
        match token {
            "gcd" => Some(Self::Gcd),
            "extended_gcd" => Some(Self::ExtendedGcd),
            "is_irreducible" => Some(Self::IsIrreducible),
            _ => None,
        }
    }

    /// The flag naming the cell's input: a seed or the trinomial's middle exponent.
    fn input_flag(self) -> &'static str {
        match self {
            Self::IsIrreducible => "--middle",
            Self::Gcd | Self::ExtendedGcd => "--seed",
        }
    }
}

fn dump(polynomials: &[&BitPoly], verdict: Option<bool>) -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    for poly in polynomials {
        for (i, word) in poly.words().iter().enumerate() {
            if i != 0 {
                write!(out, " ")?;
            }
            write!(out, "{word}")?;
        }
        writeln!(out)?;
    }
    if let Some(irreducible) = verdict {
        writeln!(out, "{}", u8::from(irreducible))?;
    }
    out.flush()
}

fn cell(args: &[String]) -> ExitCode {
    let [mode, token, degree, flag, value] = args else {
        return usage();
    };
    let (Some(operation), Ok(degree @ 0..=1_000_000), Ok(value)) = (
        Operation::parse(token),
        degree.parse::<usize>(),
        value.parse::<u64>(),
    ) else {
        return usage();
    };
    if flag != operation.input_flag() {
        return usage();
    }

    let (inputs, outputs, verdict, ns, regime) = match operation {
        Operation::Gcd | Operation::ExtendedGcd => {
            let mut state = value;
            let a = polynomial(degree, splitmix64(&mut state));
            let b = polynomial(degree, splitmix64(&mut state));
            let start = Instant::now();
            let (d, bezout) = black_box(match operation {
                Operation::Gcd => (black_box(&a).gcd(black_box(&b)), None),
                _ => {
                    let (d, s, t) = black_box(&a).extended_gcd(black_box(&b));
                    (d, Some((s, t)))
                }
            });
            let ns = start.elapsed().as_nanos();
            if let Some((s, t)) = bezout {
                if s.mul(&a) + t.mul(&b) != d {
                    eprintln!("gf2 Bézout identity failed at degree {degree}, seed {value}");
                    return ExitCode::FAILURE;
                }
            }
            (vec![a, b], vec![d], None, ns, "dense_monic")
        }
        Operation::IsIrreducible => {
            let middle = match usize::try_from(value) {
                Ok(middle @ 1..) if middle < degree => middle,
                _ => return usage(),
            };
            let f = BitPoly::from_exponents(&[degree, middle, 0]);
            let start = Instant::now();
            let irreducible = black_box(black_box(&f).is_irreducible());
            let ns = start.elapsed().as_nanos();
            let regime = if irreducible {
                "irreducible_trinomial"
            } else {
                "reducible_trinomial"
            };
            (vec![f], Vec::new(), Some(irreducible), ns, regime)
        }
    };

    if mode == "--bitpoly-smoke" {
        let all: Vec<_> = inputs.iter().chain(&outputs).collect();
        if let Err(error) = dump(&all, verdict) {
            eprintln!("could not write coefficient words: {error}");
            return ExitCode::FAILURE;
        }
    } else {
        // Trinomial rows carry the middle exponent in `k` and no seed.
        let (k, seed) = match operation {
            Operation::IsIrreducible => (value, 0),
            Operation::Gcd | Operation::ExtendedGcd => (0, value),
        };
        let throughput = 1e9 / ns as f64;
        println!("gf2,{token},GF(2)[x],0,{k},{degree},{regime},{seed},{ns},{throughput}");
    }
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: bitpoly --bitpoly-cell|--bitpoly-smoke gcd|extended_gcd DEGREE --seed UINT64\n\
         \x20      bitpoly --bitpoly-cell|--bitpoly-smoke is_irreducible DEGREE --middle K"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--bitpoly-cell" | "--bitpoly-smoke") => {
            cell(&std::env::args().skip(1).collect::<Vec<_>>())
        }
        _ => {
            let mut criterion = Criterion::default().configure_from_args();
            gcd(&mut criterion);
            criterion.final_summary();
            ExitCode::SUCCESS
        }
    }
}

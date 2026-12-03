//! Gcd and extended gcd of dense, independently seeded binary polynomials.
//! The paired NTL comparison for @/issue/17981ce0 uses the single-cell modes.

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
}

impl Operation {
    fn parse(token: &str) -> Option<Self> {
        match token {
            "gcd" => Some(Self::Gcd),
            "extended_gcd" => Some(Self::ExtendedGcd),
            _ => None,
        }
    }

    fn run(self, a: &BitPoly, b: &BitPoly) -> (BitPoly, Option<(BitPoly, BitPoly)>) {
        match self {
            Self::Gcd => (a.gcd(b), None),
            Self::ExtendedGcd => {
                let (d, s, t) = a.extended_gcd(b);
                (d, Some((s, t)))
            }
        }
    }
}

fn dump(polynomials: [&BitPoly; 3]) -> io::Result<()> {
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
    out.flush()
}

fn cell(args: &[String]) -> ExitCode {
    let [mode, token, degree, flag, seed] = args else {
        return usage();
    };
    let (Some(operation), Ok(degree @ 0..=1_000_000), Ok(seed)) = (
        Operation::parse(token),
        degree.parse::<usize>(),
        seed.parse::<u64>(),
    ) else {
        return usage();
    };
    if flag != "--seed" {
        return usage();
    }

    let mut state = seed;
    let a = polynomial(degree, splitmix64(&mut state));
    let b = polynomial(degree, splitmix64(&mut state));
    let start = Instant::now();
    let (d, bezout) = black_box(operation.run(black_box(&a), black_box(&b)));
    let ns = start.elapsed().as_nanos();

    if let Some((s, t)) = bezout {
        if s.mul(&a) + t.mul(&b) != d {
            eprintln!("gf2 Bézout identity failed at degree {degree}, seed {seed}");
            return ExitCode::FAILURE;
        }
    }
    if mode == "--bitpoly-smoke" {
        if let Err(error) = dump([&a, &b, &d]) {
            eprintln!("could not write coefficient words: {error}");
            return ExitCode::FAILURE;
        }
    } else {
        let throughput = 1e9 / ns as f64;
        println!("gf2,{token},GF(2)[x],0,0,{degree},dense_monic,{seed},{ns},{throughput}");
    }
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: bitpoly --bitpoly-cell|--bitpoly-smoke gcd|extended_gcd DEGREE --seed UINT64"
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

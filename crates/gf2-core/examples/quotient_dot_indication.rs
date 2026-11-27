//! Seeded indication of delayed and fully reduced quotient dot products.

use gf2_core::bench_seed::MASTER_SEED;
use gf2_core::field::{ConstField, FieldVec};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::hint::black_box;
use std::time::Instant;

struct Gf49;
impl ConstQuotientConfig<2> for Gf49 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

const P62: u64 = 4611686018427387847;
struct P62Quartic;
impl ConstQuotientConfig<4> for P62Quartic {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 4] = [Fp::new(2), Fp::new(1), Fp::new(0), Fp::new(0)];
}

fn median_ns<F>(mut path: impl FnMut() -> F) -> u128 {
    for _ in 0..3 {
        black_box(path());
    }
    let mut times = [0; 21];
    for time in &mut times {
        let start = Instant::now();
        black_box(path());
        *time = start.elapsed().as_nanos();
    }
    times.sort_unstable();
    times[10]
}

fn run<const R: usize, const P: u64, C>(len: usize) -> bool
where
    C: ConstQuotientConfig<R, BaseField = Fp<P>>,
{
    let mut rng = StdRng::seed_from_u64(MASTER_SEED);
    let mut vector = || -> FieldVec<ConstQuotient<R, C>> {
        (0..len)
            .map(|_| ConstQuotient::new(std::array::from_fn(|_| Fp::new(rng.gen_range(0..P)))))
            .collect()
    };
    let (a, b) = (vector(), vector());
    let delayed = || black_box(&a).dot_product(black_box(&b));
    let reduced = || {
        let (a, b) = (black_box(a.as_slice()), black_box(b.as_slice()));
        let mut acc = ConstQuotient::<R, C>::zero();
        for i in 0..a.len() {
            acc += a[i] * b[i];
        }
        acc
    };
    println!("path=delayed median_ns={}", median_ns(delayed));
    println!("path=fully_reduced median_ns={}", median_ns(reduced));
    let agree = delayed() == reduced();
    println!("agree={agree}");
    agree
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut len = 4096;
    let mut field = String::from("7^2");
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--len" => len = value.parse()?,
            "--field" => field = value,
            _ => return Err(format!("unknown option {flag}").into()),
        }
    }
    if len == 0 {
        return Err("--len must be positive".into());
    }
    let agree = match field.as_str() {
        "7^2" => run::<2, 7, Gf49>(len),
        "p62^4" => run::<4, P62, P62Quartic>(len),
        _ => return Err("--field must be 7^2 or p62^4".into()),
    };
    if !agree {
        return Err("dot products disagree".into());
    }
    Ok(())
}

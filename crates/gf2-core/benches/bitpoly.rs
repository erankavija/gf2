//! Gcd and extended gcd of dense, independently seeded binary polynomials.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::rng::splitmix64;
use gf2_core::BitPoly;
use std::hint::black_box;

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

criterion_group!(benches, gcd);
criterion_main!(benches);

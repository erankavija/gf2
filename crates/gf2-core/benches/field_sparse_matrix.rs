//! Benchmarks [`SpFieldMatrix`] `matvec` at densities 1% and 5% for
//! `n ∈ {256, 1024, 4096}` over `Fp<2^31-1>` and GF(2^8).

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::bench_seed::{fp_sparse_from_seed, gf2m_wide_1_sparse_from_seed};
use gf2_core::field::test_random_matrix::{random_fp_vec, random_gf2m_wide_1_vec};
use gf2_core::gf2m::Poly11b;

const MERSENNE_31: u64 = 2_147_483_647;

const SIZES: &[usize] = &[256, 1024, 4096];
const DENSITIES: &[f64] = &[0.01, 0.05];

fn bench_spmv_mersenne31(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_sparse_matrix/spmv_mersenne31");
    for &density in DENSITIES {
        for &n in SIZES {
            let a = fp_sparse_from_seed::<MERSENNE_31>(n, n, density, 0xA1 ^ n as u64);
            let x = random_fp_vec::<MERSENNE_31>(n, 0xA2 ^ n as u64);
            let id = BenchmarkId::new(format!("density_{density:.2}"), n);
            group.bench_with_input(id, &n, |bench, _| {
                bench.iter(|| {
                    let y = black_box(&a).matvec(black_box(&x));
                    black_box(y);
                });
            });
        }
    }
    group.finish();
}

fn bench_spmv_gf2m8(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_sparse_matrix/spmv_gf2m8");
    for &density in DENSITIES {
        for &n in SIZES {
            let a = gf2m_wide_1_sparse_from_seed::<Poly11b>(n, n, density, 0xB1 ^ n as u64);
            let x = random_gf2m_wide_1_vec::<Poly11b>(n, 0xB2 ^ n as u64);
            let id = BenchmarkId::new(format!("density_{density:.2}"), n);
            group.bench_with_input(id, &n, |bench, _| {
                bench.iter(|| {
                    let y = black_box(&a).matvec(black_box(&x));
                    black_box(y);
                });
            });
        }
    }
    group.finish();
}

criterion_group!(benches, bench_spmv_mersenne31, bench_spmv_gf2m8);
criterion_main!(benches);

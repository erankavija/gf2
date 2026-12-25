//! Benchmarks `FieldMatrix` multiplication at n = 64, 256, 1024 over
//! `Fp<2^31-1>` and GF(2^8).

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
use gf2_core::gf2m::Poly11b;

const MERSENNE_31: u64 = 2_147_483_647;

const SIZES: &[usize] = &[64, 256, 1024];

fn bench_gemm_fp_mersenne31(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_matrix_gemm/fp_mersenne31");
    for &n in SIZES {
        group.throughput(Throughput::Elements((n * n * n) as u64));
        let a = random_fp::<MERSENNE_31>(n, n, 0xAA ^ n as u64);
        let b = random_fp::<MERSENNE_31>(n, n, 0xBB ^ n as u64);
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |bench, _| {
            bench.iter(|| {
                let out: FieldMatrix<_> = (black_box(&a) * black_box(&b)).into();
                black_box(out);
            });
        });
    }
    group.finish();
}

fn bench_gemm_gf2m8(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_matrix_gemm/gf2m8_aes");
    for &n in SIZES {
        group.throughput(Throughput::Elements((n * n * n) as u64));
        let a = random_gf2m_wide_1::<Poly11b>(n, n, 0xCC ^ n as u64);
        let b = random_gf2m_wide_1::<Poly11b>(n, n, 0xDD ^ n as u64);
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |bench, _| {
            bench.iter(|| {
                let out: FieldMatrix<_> = (black_box(&a) * black_box(&b)).into();
                black_box(out);
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_gemm_fp_mersenne31, bench_gemm_gf2m8);
criterion_main!(benches);

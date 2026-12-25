//! Benchmarks PLE decomposition, row echelon form and both RREF forms over `Fp<MERSENNE_31>` and a GF(2^8)
//! `Gf2mWide<1>` configuration.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
use gf2_core::gf2m::{Gf2mWide, Poly11b};

const MERSENNE_31: u64 = 2_147_483_647;

type Gf2m8 = Gf2mWide<1, Poly11b>;

const SIZES: &[usize] = &[64, 256, 1024];

fn random_gf2m8(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m8> {
    random_gf2m_wide_1::<Poly11b>(rows, cols, seed)
}

fn bench_ple(c: &mut Criterion) {
    let mut group = c.benchmark_group("ple/ple");
    for &n in SIZES {
        let a_fp = random_fp::<MERSENNE_31>(n, n, 0xCAFE);
        let a_gf = random_gf2m8(n, n, 0xCAFE);
        group.bench_with_input(BenchmarkId::new("Fp_M31", n), &n, |b, _| {
            b.iter_batched(
                || a_fp.clone(),
                |a| black_box(a).ple(),
                BatchSize::LargeInput,
            );
        });
        group.bench_with_input(BenchmarkId::new("Gf2m8", n), &n, |b, _| {
            b.iter_batched(
                || a_gf.clone(),
                |a| black_box(a).ple(),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

fn bench_row_echelon(c: &mut Criterion) {
    let mut group = c.benchmark_group("ple/row_echelon");
    for &n in SIZES {
        let a_fp = random_fp::<MERSENNE_31>(n, n, 0xBEEF);
        let a_gf = random_gf2m8(n, n, 0xBEEF);
        group.bench_with_input(BenchmarkId::new("Fp_M31", n), &n, |b, _| {
            b.iter(|| {
                let r = black_box(&a_fp).row_echelon();
                black_box(r);
            });
        });
        group.bench_with_input(BenchmarkId::new("Gf2m8", n), &n, |b, _| {
            b.iter(|| {
                let r = black_box(&a_gf).row_echelon();
                black_box(r);
            });
        });
    }
    group.finish();
}

fn bench_rref(c: &mut Criterion) {
    let mut group = c.benchmark_group("ple/rref");
    for &n in SIZES {
        let a_fp = random_fp::<MERSENNE_31>(n, n, 0xFEED);
        let a_gf = random_gf2m8(n, n, 0xFEED);
        group.bench_with_input(BenchmarkId::new("Fp_M31", n), &n, |b, _| {
            b.iter(|| {
                let r = black_box(&a_fp).rref();
                black_box(r);
            });
        });
        group.bench_with_input(BenchmarkId::new("Gf2m8", n), &n, |b, _| {
            b.iter(|| {
                let r = black_box(&a_gf).rref();
                black_box(r);
            });
        });
        group.bench_with_input(
            BenchmarkId::new("rref_with_transform/Fp_M31", n),
            &n,
            |b, _| {
                b.iter(|| black_box(black_box(&a_fp).rref_with_transform()));
            },
        );
        group.bench_with_input(
            BenchmarkId::new("rref_with_transform/Gf2m8", n),
            &n,
            |b, _| {
                b.iter(|| black_box(black_box(&a_gf).rref_with_transform()));
            },
        );
    }
    group.finish();
}

criterion_group! {
    name = ple_benches;
    config = Criterion::default().sample_size(10);
    targets = bench_ple, bench_row_echelon, bench_rref
}
criterion_main!(ple_benches);

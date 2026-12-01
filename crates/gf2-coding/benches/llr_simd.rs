//! Benchmarks of the LLR batch operations `boxplus_minsum_n`,
//! `saturate_batch` and `hard_decision_batch`.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_coding::llr::Llr;
use gf2_kernels_simd::llr::{try_hard_decision_f32_batch, try_saturate_f32_batch};

fn bench_boxplus_minsum_n(c: &mut Criterion) {
    let mut group = c.benchmark_group("llr_boxplus_minsum_n");

    for size in [8, 16, 32, 64, 128, 256] {
        let llrs: Vec<Llr> = (0..size)
            .map(|i| {
                let val = (i as f32) * 0.1;
                if i % 3 == 0 {
                    Llr::new(-val)
                } else {
                    Llr::new(val)
                }
            })
            .collect();

        group.bench_with_input(BenchmarkId::from_parameter(size), &llrs, |b, llrs| {
            b.iter(|| black_box(Llr::boxplus_minsum_n(llrs)));
        });
    }

    group.finish();
}

const BATCH_LENGTHS: [usize; 8] = [7, 8, 9, 64, 256, 1024, 4096, 4097];

fn bench_saturate_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("llr_saturate_batch");
    let has_avx2 = try_saturate_f32_batch(&[], 10.0, Llr::value, Llr::new).is_some();
    for size in BATCH_LENGTHS {
        let llrs: Vec<_> = (0..size)
            .map(|i| Llr::new(i as f32 * 0.5 - 100.0))
            .collect();
        group.bench_with_input(BenchmarkId::new("scalar", size), &llrs, |b, llrs| {
            b.iter(|| {
                let saturated: Vec<_> = llrs.iter().map(|llr| llr.saturate(10.0)).collect();
                black_box(saturated)
            });
        });
        if has_avx2 {
            group.bench_with_input(BenchmarkId::new("avx2", size), &llrs, |b, llrs| {
                b.iter(|| {
                    black_box(try_saturate_f32_batch(llrs, 10.0, Llr::value, Llr::new).unwrap())
                });
            });
        }
    }
    group.finish();
}

fn bench_hard_decision_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("llr_hard_decision_batch");
    let has_avx2 = try_hard_decision_f32_batch(&[], Llr::value).is_some();
    for size in BATCH_LENGTHS {
        let llrs: Vec<_> = (0..size).map(|i| Llr::new(i as f32 * 0.1 - 50.0)).collect();
        group.bench_with_input(BenchmarkId::new("scalar", size), &llrs, |b, llrs| {
            b.iter(|| {
                let decisions: Vec<_> = llrs.iter().map(|llr| llr.hard_decision()).collect();
                black_box(decisions)
            });
        });
        if has_avx2 {
            group.bench_with_input(BenchmarkId::new("avx2", size), &llrs, |b, llrs| {
                b.iter(|| black_box(try_hard_decision_f32_batch(llrs, Llr::value).unwrap()));
            });
        }
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_boxplus_minsum_n,
    bench_saturate_batch,
    bench_hard_decision_batch
);
criterion_main!(benches);

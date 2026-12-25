// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use gf2_core::BitVec;

fn sizes() -> Vec<usize> {
    let mut v = vec![1usize << 10, 1 << 12, 1 << 14, 1 << 16, 1 << 18, 1 << 20];
    if std::env::var("GF2_BENCH_INCLUDE_8M")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        v.push(1 << 23);
    }
    v
}

fn bench_op(c: &mut Criterion, name: &str, mut f: impl FnMut(&mut BitVec, &BitVec)) {
    let mut group = c.benchmark_group(name);
    let sizes = sizes();
    for &sz_bytes in &sizes {
        let len_bits = sz_bytes * 8;
        let a = BitVec::random_seeded(len_bits, 0xA5A5_0000);
        let b = BitVec::random_seeded(len_bits, 0x5A5A_0000);
        group.throughput(Throughput::Bytes(sz_bytes as u64));
        group.bench_with_input(BenchmarkId::new(name, sz_bytes), &sz_bytes, |bencher, _| {
            bencher.iter_batched(
                || a.clone(),
                |mut dst| {
                    f(&mut dst, &b);
                    black_box(&dst);
                },
                criterion::BatchSize::SmallInput,
            )
        });
    }
    group.finish();
}

fn bench_wide_logical(c: &mut Criterion) {
    bench_op(c, "xor_into", |dst, b| dst.xor_into(b));
    bench_op(c, "and_into", |dst, b| dst.and_into(b));
    bench_op(c, "or_into", |dst, b| dst.or_into(b));

    let mut group = c.benchmark_group("not_into");
    let sizes = sizes();
    for &sz_bytes in &sizes {
        let len_bits = sz_bytes * 8;
        let a = BitVec::random_seeded(len_bits, 0xFACE_F00D);
        group.throughput(Throughput::Bytes(sz_bytes as u64));
        group.bench_with_input(
            BenchmarkId::new("not_into", sz_bytes),
            &sz_bytes,
            |bencher, _| {
                bencher.iter_batched(
                    || a.clone(),
                    |mut dst| {
                        dst.not_into();
                        black_box(&dst);
                    },
                    criterion::BatchSize::SmallInput,
                )
            },
        );
    }
    group.finish();

    let mut group = c.benchmark_group("count_ones");
    for &sz_bytes in &sizes {
        let len_bits = sz_bytes * 8;
        let a = BitVec::random_seeded(len_bits, 0xC0FF_EE00);
        group.throughput(Throughput::Bytes(sz_bytes as u64));
        group.bench_with_input(
            BenchmarkId::new("count_ones", sz_bytes),
            &sz_bytes,
            |bencher, _| {
                bencher.iter(|| {
                    let cnt = a.count_ones();
                    black_box(cnt);
                })
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_wide_logical);
criterion_main!(benches);

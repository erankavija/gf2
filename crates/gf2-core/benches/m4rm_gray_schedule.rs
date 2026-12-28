// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::alg::m4rm::multiply;
use gf2_core::matrix::BitMatrix;
use gf2_core::reference::{Extent, M4rmShape, Routes, SkinnyOutput};

fn bench_gray_schedule(c: &mut Criterion) {
    let mut group = c.benchmark_group("m4rm_gray_schedule");
    group.sample_size(10);

    for size in [1024, 2048, 4096] {
        let a = BitMatrix::random_seeded(size, size, 0x380e_041a);
        let b = BitMatrix::random_seeded(size, size, 0x380e_041b);

        group.bench_with_input(
            BenchmarkId::new("production_auto", size),
            &size,
            |bench, _| {
                bench.iter(|| {
                    let _result = multiply(black_box(&a), black_box(&b));
                });
            },
        );

        for (width, count) in [(6, 8), (7, 8), (8, 8), (8, 4)] {
            let exact = |n: usize| Extent::Exactly(n.try_into().unwrap());
            let shape = M4rmShape::AUTOMATIC
                .with_table_width(exact(width))
                .with_table_count(exact(count));
            let routes = Routes::AUTOMATIC
                .with_m4rm(shape)
                .with_skinny_output(SkinnyOutput::Baseline);
            let label = format!("tables_{count}_width_{width}");
            group.bench_with_input(BenchmarkId::new(label, size), &size, |bench, _| {
                bench.iter(|| {
                    gf2_core::reference::m4rm_multiply_serial(routes, black_box(&a), black_box(&b))
                });
            });
        }
    }

    group.finish();
}

criterion_group!(benches, bench_gray_schedule);
criterion_main!(benches);

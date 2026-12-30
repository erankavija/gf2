//! Compares the serial and row-partitioned M4RM products in fixed-size pools.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::alg::m4rm::multiply;
use gf2_core::reference::{m4rm_multiply_parallel, Routes};
use gf2_core::BitMatrix;
use std::cell::OnceCell;
use std::hint::black_box;

fn bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("matmul_parallel");
    for workers in [1, 12] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap();
        for n in [64, 128, 256, 512, 1024, 2048, 4096] {
            let inputs = OnceCell::new();
            for (route, product) in [
                (
                    "serial",
                    multiply as fn(&BitMatrix, &BitMatrix) -> BitMatrix,
                ),
                ("rayon", |a, b| {
                    m4rm_multiply_parallel(Routes::AUTOMATIC, a, b)
                }),
            ] {
                group.bench_function(
                    BenchmarkId::new(format!("{route}-{workers}"), n),
                    |bencher| {
                        let (a, b) = inputs.get_or_init(|| {
                            let a = BitMatrix::random_seeded(n, n, 42);
                            let b = BitMatrix::random_seeded(n, n, 43);
                            assert_eq!(
                                multiply(&a, &b),
                                pool.install(|| m4rm_multiply_parallel(Routes::AUTOMATIC, &a, &b))
                            );
                            (a, b)
                        });
                        pool.install(|| bencher.iter(|| product(black_box(a), black_box(b))));
                    },
                );
            }
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);

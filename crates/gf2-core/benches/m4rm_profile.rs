// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use gf2_core::alg::m4rm::multiply;
use gf2_core::matrix::BitMatrix;

fn bench_m4rm_1024(c: &mut Criterion) {
    let a = BitMatrix::random_seeded(1024, 1024, 42);
    let b = BitMatrix::random_seeded(1024, 1024, 43);

    c.bench_function("m4rm_1024x1024", |bench| {
        bench.iter(|| {
            let _result = multiply(black_box(&a), black_box(&b));
        });
    });
}

criterion_group!(benches, bench_m4rm_1024);
criterion_main!(benches);

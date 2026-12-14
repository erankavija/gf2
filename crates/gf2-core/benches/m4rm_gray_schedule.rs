use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::alg::m4rm::{multiply, multiply_with_selectors_for_test};
use gf2_core::matrix::BitMatrix;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

fn random_matrix(rows: usize, cols: usize, seed: u64) -> BitMatrix {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut m = BitMatrix::zeros(rows, cols);
    for r in 0..rows {
        for c in 0..cols {
            if rng.gen_bool(0.5) {
                m.set(r, c, true);
            }
        }
    }
    m
}

fn bench_gray_schedule(c: &mut Criterion) {
    let mut group = c.benchmark_group("m4rm_gray_schedule");
    group.sample_size(10);

    for size in [1024, 2048, 4096] {
        let a = random_matrix(size, size, 0x380e_041a);
        let b = random_matrix(size, size, 0x380e_041b);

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
            let selectors =
                gf2_core::tuning::M4rmSelectors::try_new(Some(width), Some(count), None).unwrap();
            let label = format!("tables_{count}_width_{width}");
            group.bench_with_input(BenchmarkId::new(label, size), &size, |bench, _| {
                bench.iter(|| {
                    multiply_with_selectors_for_test(black_box(&a), black_box(&b), &selectors)
                });
            });
        }
    }

    group.finish();
}

criterion_group!(benches, bench_gray_schedule);
criterion_main!(benches);

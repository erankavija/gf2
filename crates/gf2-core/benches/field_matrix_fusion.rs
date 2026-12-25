//! Benchmarks the fused `(&a * &b + &c).into()` expression against the eager
//! two-step product then sum on `Fp<2^31-1>`.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::gfp::Fp;

const MERSENNE_31: u64 = 2_147_483_647;
type M31 = Fp<MERSENNE_31>;

const SIZES: &[usize] = &[256, 1024];

fn bench_fused_vs_eager_product_plus(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_matrix_fusion/product_plus");
    for &n in SIZES {
        group.throughput(Throughput::Elements((n * n * n) as u64));
        let a = random_fp::<MERSENNE_31>(n, n, 0xF1 ^ n as u64);
        let b = random_fp::<MERSENNE_31>(n, n, 0xF2 ^ n as u64);
        let c_mat = random_fp::<MERSENNE_31>(n, n, 0xF3 ^ n as u64);

        group.bench_with_input(
            BenchmarkId::new("fused_gemm_with_beta", n),
            &n,
            |bench, _| {
                bench.iter(|| {
                    let out: FieldMatrix<M31> =
                        (black_box(&a) * black_box(&b) + black_box(&c_mat)).into();
                    black_box(out);
                });
            },
        );

        group.bench_with_input(BenchmarkId::new("eager_two_step", n), &n, |bench, _| {
            bench.iter(|| {
                let t: FieldMatrix<M31> = (black_box(&a) * black_box(&b)).into();
                let r: FieldMatrix<M31> = (black_box(&t) + black_box(&c_mat)).into();
                black_box(r);
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_fused_vs_eager_product_plus);
criterion_main!(benches);

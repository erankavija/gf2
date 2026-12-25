//! Benchmarks [`SpFieldMatrix::matmul`] on square operands over `Fp<7>`,
//! `Fp<65521>`, GF(2^8) and GF(2^32).

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::bench_seed::{fp_sparse_from_seed, gf2m_wide_1_sparse_from_seed};
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig, Poly11b};
use gf2_core::gfp::Fp;

type Gf2m8 = Gf2mWide<1, Poly11b>;

/// GF(2^32) in one storage word.
struct MmGf2m32Cfg;
impl Gf2mWideConfig<1> for MmGf2m32Cfg {
    const M: usize = 32;
    // x^32 + x^22 + x^2 + x + 1; the leading bit is implicit.
    const MODULUS: [u64; 1] = [(1u64 << 22) | 0b111];
    const NAME: &'static str = "MmGf2m32Cfg";
}
type Gf2m32 = Gf2mWide<1, MmGf2m32Cfg>;

/// `(n, density, label)` cells.
fn cells() -> Vec<(usize, f64, &'static str)> {
    let n1 = 1024usize;
    let n2 = 4096usize;
    let d1 = 1.0 / (n1 as f64);
    let d2 = (n2 as f64).log2() / (n2 as f64);
    vec![(n1, d1, "n1024_d1_over_n"), (n2, d2, "n4096_dlogn_over_n")]
}

fn bench_with_label<F, Build>(c: &mut Criterion, label: &str, build: Build)
where
    F: FiniteField,
    Build: Fn(usize, usize, f64, u64) -> SpFieldMatrix<F>,
{
    let group_name = format!("sparse_field_matmul/{label}");
    let mut group = c.benchmark_group(&group_name);
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(5));
    for (n, density, cell_label) in cells() {
        let a = build(n, n, density, 0xA1 ^ n as u64);
        let b = build(n, n, density, 0xB2 ^ n as u64);
        group.bench_with_input(BenchmarkId::from_parameter(cell_label), &n, |bench, _| {
            bench.iter(|| {
                let c = black_box(&a).matmul(black_box(&b));
                black_box(c);
            });
        });
    }
    group.finish();
}

fn bench_fp7(c: &mut Criterion) {
    bench_with_label::<Fp<7>, _>(c, "Fp_7", fp_sparse_from_seed::<7>);
}

fn bench_fp65521(c: &mut Criterion) {
    bench_with_label::<Fp<65521>, _>(c, "Fp_65521", fp_sparse_from_seed::<65521>);
}

fn bench_gf2m8(c: &mut Criterion) {
    bench_with_label::<Gf2m8, _>(c, "Gf2m_u8_AES", gf2m_wide_1_sparse_from_seed::<Poly11b>);
}

fn bench_gf2m32(c: &mut Criterion) {
    bench_with_label::<Gf2m32, _>(
        c,
        "Gf2m_u32_Conway",
        gf2m_wide_1_sparse_from_seed::<MmGf2m32Cfg>,
    );
}

criterion_group!(benches, bench_fp7, bench_fp65521, bench_gf2m8, bench_gf2m32);
criterion_main!(benches);

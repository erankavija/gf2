//! Benchmarks `SpFieldMatrix::rref` over GF(2^8) and GF(2^16) at
//! `n ∈ {256, 1024}` with ten expected non-zeros per row.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::bench_seed::gf2m_wide_1_sparse_from_seed;
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{DvbT2Degree16, Gf2mWide, Poly11b};

type Gf2m8 = Gf2mWide<1, Poly11b>;

/// GF(2^16) with `x^16 + x^5 + x^3 + x^2 + 1`.
type Gf2m16 = Gf2mWide<1, DvbT2Degree16>;

/// `(n, density, label)` cells.
fn cells() -> Vec<(usize, f64, &'static str)> {
    vec![
        (256, 3.906_250e-2, "n256_d3.906e-2_csr"),
        (1024, 9.765_625e-3, "n1024_d9.766e-3_csr"),
    ]
}

fn bench_with_label<F, Build>(c: &mut Criterion, label: &str, build: Build)
where
    F: FiniteField,
    Build: Fn(usize, usize, f64, u64) -> SpFieldMatrix<F>,
{
    let group_name = format!("sparse_rref_scorecard/{label}");
    let mut group = c.benchmark_group(&group_name);
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(5));
    for (n, density, cell_label) in cells() {
        let a = build(n, n, density, 0xC0DE ^ n as u64);
        group.bench_with_input(BenchmarkId::from_parameter(cell_label), &n, |bench, _| {
            bench.iter(|| {
                let r = black_box(&a).rref();
                black_box(r);
            });
        });
    }
    group.finish();
}

fn bench_gf2m8(c: &mut Criterion) {
    bench_with_label::<Gf2m8, _>(c, "Gf2m_u8_AES", gf2m_wide_1_sparse_from_seed::<Poly11b>);
}

fn bench_gf2m16(c: &mut Criterion) {
    bench_with_label::<Gf2m16, _>(
        c,
        "Gf2m_u16_Conway",
        gf2m_wide_1_sparse_from_seed::<DvbT2Degree16>,
    );
}

criterion_group!(benches, bench_gf2m8, bench_gf2m16);
criterion_main!(benches);

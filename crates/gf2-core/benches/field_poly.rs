//! Benchmarks [`gf2_core::field::FieldPoly`] on `Fp<65537>`, `Gf256`,
//! `GF(2^16)`, and `Fp<2^61 - 1>`: batch evaluation, polynomial multiplication,
//! interpolation, and division routes.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use gf2_core::field::poly::{
    batch_evaluate_subproduct, batch_evaluate_subproduct_two_adic, mul_two_adic,
};
use gf2_core::field::{FieldPoly, FiniteField};
use gf2_core::gf2m::{DvbT2Degree16, Gf256, Gf2mWide, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, PolynomialSelectors,
    PreparedEnvelope, ProfileId,
};

type F = Fp<65537>;
type Fp61 = Fp<2_305_843_009_213_693_951>;

fn make_poly_from<F: FiniteField>(
    n: usize,
    mut coefficient: impl FnMut(usize) -> F,
) -> FieldPoly<F> {
    FieldPoly::new((0..n).map(|i| coefficient(i)).collect())
}

fn make_points_from<F: FiniteField>(k: usize, mut point: impl FnMut(usize) -> F) -> Vec<F> {
    (0..k).map(|i| point(i)).collect()
}

fn make_poly(n: usize) -> FieldPoly<F> {
    let modulus: u64 = 65537;
    let mut coeffs: Vec<F> = (0..n)
        .map(|i| {
            let v = ((i as u64).wrapping_mul(2_654_435_761) % (modulus - 1)) + 1;
            F::new(v)
        })
        .collect();
    // A non-zero leading coefficient keeps the degree at `n - 1`.
    *coeffs.last_mut().unwrap() = F::new(1);
    FieldPoly::new(coeffs)
}

fn make_points(k: usize) -> Vec<F> {
    let modulus: u64 = 65537;
    (0..k)
        .map(|i| F::new(((i as u64).wrapping_mul(1_000_003) % (modulus - 1)) + 1))
        .collect()
}

fn bench_batch_evaluate(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_poly_batch_evaluate_fp65537");
    group.sample_size(20);

    let ns = [16usize, 64, 256, 1024, 2048, 4096, 8192];
    let ks = [16usize, 64, 256, 1024, 2048, 4096, 8192];

    for &n in &ns {
        let poly = make_poly(n);
        for &k in &ks {
            let points = make_points(k);
            let id_fmt = format!("n{n}_k{k}");

            group.bench_with_input(
                BenchmarkId::new("dispatcher", &id_fmt),
                &(&poly, &points),
                |b, (p, xs)| {
                    b.iter(|| black_box(p.batch_evaluate(xs)));
                },
            );

            group.bench_with_input(
                BenchmarkId::new("dispatcher_two_adic", &id_fmt),
                &(&poly, &points),
                |b, (p, xs)| {
                    b.iter(|| black_box(p.batch_evaluate_two_adic(xs)));
                },
            );

            group.bench_with_input(
                BenchmarkId::new("subproduct", &id_fmt),
                &(&poly, &points),
                |b, (p, xs)| {
                    b.iter(|| black_box(batch_evaluate_subproduct(black_box(*p), black_box(*xs))));
                },
            );

            group.bench_with_input(
                BenchmarkId::new("subproduct_two_adic", &id_fmt),
                &(&poly, &points),
                |b, (p, xs)| {
                    b.iter(|| {
                        black_box(batch_evaluate_subproduct_two_adic(
                            black_box(*p),
                            black_box(*xs),
                        ))
                    });
                },
            );

            group.bench_with_input(
                BenchmarkId::new("naive", &id_fmt),
                &(&poly, &points),
                |b, (p, xs)| {
                    b.iter(|| {
                        let out: Vec<F> = xs.iter().map(|x| p.eval(x)).collect();
                        black_box(out)
                    });
                },
            );
        }
    }

    group.finish();
}

fn make_batch(k: usize) -> Vec<FieldPoly<F>> {
    let modulus: u64 = 65537;
    (0..k)
        .map(|seed| {
            let mut rng = gf2_core::rng::Lcg::new((seed as u64).wrapping_add(1));
            rng.next_u64();
            let coeffs: Vec<F> = (0..=8)
                .map(|_| F::new((rng.next_u64() >> 33) % (modulus - 1) + 1))
                .collect();
            FieldPoly::new(coeffs)
        })
        .collect()
}

fn bench_batch_mul(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_poly_batch_mul_fp65537");
    group.sample_size(20);

    for &k in &[8usize, 32, 128] {
        let polys = make_batch(k);
        let sample = F::new(1);

        group.bench_with_input(BenchmarkId::new("balanced_tree", k), &polys, |b, ps| {
            b.iter(|| black_box(FieldPoly::batch_mul(black_box(ps))));
        });

        group.bench_with_input(BenchmarkId::new("left_fold", k), &polys, |b, ps| {
            b.iter(|| {
                let linear = ps.iter().fold(FieldPoly::one_like(&sample), |a, b| &a * b);
                black_box(linear)
            });
        });
    }

    group.finish();
}

fn make_ntt_poly(n: usize, seed: u64) -> FieldPoly<F> {
    let modulus: u64 = 65537;
    let mut rng = gf2_core::rng::Lcg::new(seed | 1);
    let coeffs: Vec<F> = (0..n)
        .map(|_| F::new((rng.next_u64() >> 33) % modulus))
        .collect();
    FieldPoly::new(coeffs)
}

fn bench_ntt_vs_karatsuba(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_poly_mul_fp65537");
    group.sample_size(20);

    for &n in &[64usize, 128, 256, 512, 1024] {
        let a = make_ntt_poly(n, 0xa5a5_5a5a_a5a5_5a5a);
        let b = make_ntt_poly(n, 0x5a5a_a5a5_5a5a_a5a5);

        group.bench_with_input(BenchmarkId::new("karatsuba", n), &(&a, &b), |bh, (p, q)| {
            bh.iter(|| black_box(black_box(*p).mul(black_box(*q))));
        });

        group.bench_with_input(BenchmarkId::new("ntt", n), &(&a, &b), |bh, (p, q)| {
            bh.iter(|| black_box(black_box(*p).mul_ntt(black_box(*q))));
        });

        group.bench_with_input(
            BenchmarkId::new("mul_two_adic", n),
            &(&a, &b),
            |bh, (p, q)| {
                bh.iter(|| black_box(mul_two_adic(black_box(*p), black_box(*q))));
            },
        );
    }

    group.finish();
}

/// The x stride is odd, so the points are distinct for `n ≤ 65536`.
fn make_interp_points(n: usize) -> Vec<(F, F)> {
    let modulus: u64 = 65537;
    (0..n)
        .map(|i| {
            let x = ((i as u64).wrapping_mul(1_000_003) % (modulus - 1)) + 1;
            let y = ((i as u64).wrapping_mul(999_983) % (modulus - 1)) + 1;
            (F::new(x), F::new(y))
        })
        .collect()
}

fn bench_interpolate(c: &mut Criterion) {
    use gf2_core::field::poly_interpolate::{interpolate_barycentric, interpolate_fast};

    let mut group = c.benchmark_group("field_poly_interpolate_fp65537");
    group.sample_size(10);

    for &n in &[4usize, 8, 16, 32, 64, 128, 256, 512, 1024, 2048] {
        let points = make_interp_points(n);

        group.bench_with_input(BenchmarkId::new("naive", n), &points, |b, pts| {
            b.iter(|| black_box(interpolate_barycentric(black_box(pts)).unwrap()));
        });

        group.bench_with_input(BenchmarkId::new("fast", n), &points, |b, pts| {
            b.iter(|| black_box(interpolate_fast(black_box(pts)).unwrap()));
        });
    }

    group.finish();
}

fn make_div_rem_pair(n: usize, m: usize) -> (FieldPoly<F>, FieldPoly<F>) {
    let modulus: u64 = 65537;
    let mut rng_a = gf2_core::rng::Lcg::new(0xa5a5_5a5a_a5a5_5a5a);
    let mut a_coeffs: Vec<F> = (0..n)
        .map(|_| F::new((rng_a.next_u64() >> 33) % (modulus - 1) + 1))
        .collect();
    *a_coeffs.last_mut().unwrap() = F::new(1);

    let mut rng_b = gf2_core::rng::Lcg::new(0x5a5a_a5a5_5a5a_a5a5);
    let mut b_coeffs: Vec<F> = (0..m)
        .map(|_| F::new((rng_b.next_u64() >> 33) % (modulus - 1) + 1))
        .collect();
    *b_coeffs.last_mut().unwrap() = F::new(1);

    (FieldPoly::new(a_coeffs), FieldPoly::new(b_coeffs))
}

fn bench_div_rem(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_poly_div_rem_fp65537");
    group.sample_size(10);

    let sizes = [
        (128usize, 64usize),
        (256, 128),
        (512, 256),
        (1024, 512),
        (2048, 1024),
    ];

    for &(n, m) in &sizes {
        let (dividend, divisor) = make_div_rem_pair(n, m);
        let id_fmt = format!("n{n}_m{m}");

        group.bench_with_input(
            BenchmarkId::new("schoolbook", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem(black_box(*d))));
            },
        );

        group.bench_with_input(
            BenchmarkId::new("fast", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem_fast(black_box(*d))));
            },
        );

        group.bench_with_input(
            BenchmarkId::new("auto", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem_auto(black_box(*d))));
            },
        );
    }

    for &(n, m) in &[
        (2049usize, 2048usize),
        (2304, 2048),
        (4096, 4032),
        (4096, 1024),
        (4096, 2048),
        (8192, 4096),
        (1536, 512),
    ] {
        let (dividend, divisor) = make_div_rem_pair(n, m);
        let id_fmt = format!("n{n}_m{m}");

        group.bench_with_input(
            BenchmarkId::new("schoolbook", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem(black_box(*d))));
            },
        );
        group.bench_with_input(
            BenchmarkId::new("fast", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem_fast(black_box(*d))));
            },
        );
        group.bench_with_input(
            BenchmarkId::new("auto", &id_fmt),
            &(&dividend, &divisor),
            |b, (a, d)| {
                b.iter(|| black_box(black_box(*a).div_rem_auto(black_box(*d))));
            },
        );
    }

    group.finish();
}

fn bench_mul_unbalanced_fp65537(c: &mut Criterion) {
    let mut group = c.benchmark_group("field_poly_mul_unbalanced_fp65537");
    group.sample_size(20);

    for &(a_len, b_len) in &[
        (2usize, 383usize),
        (8, 377),
        (32, 353),
        (2, 4096),
        (64, 4096),
        (34, 10001),
        (96, 96),
        (128, 128),
        (192, 192),
        (256, 256),
    ] {
        let a = make_poly(a_len);
        let b = make_poly(b_len);
        let id = format!("a{a_len}_b{b_len}");

        group.bench_with_input(
            BenchmarkId::new("karatsuba", &id),
            &(&a, &b),
            |bh, (p, q)| {
                bh.iter(|| black_box(black_box(*p).mul(black_box(*q))));
            },
        );

        let ntt_len = (a_len + b_len - 1).next_power_of_two();
        if ntt_len <= (1 << 16) {
            group.bench_with_input(BenchmarkId::new("ntt", &id), &(&a, &b), |bh, (p, q)| {
                bh.iter(|| black_box(black_box(*p).mul_ntt(black_box(*q))));
            });
        }

        group.bench_with_input(
            BenchmarkId::new("mul_two_adic", &id),
            &(&a, &b),
            |bh, (p, q)| {
                bh.iter(|| black_box(mul_two_adic(black_box(*p), black_box(*q))));
            },
        );
    }

    group.finish();
}

/// Installs `GF2_BENCH_KARATSUBA_MIN_DEGREE` as `polynomial.karatsuba_min_degree`
/// and returns the arm name. Tuning resolves once per process, so each value
/// of the control is one process.
fn karatsuba_min_degree_arm() -> String {
    let Ok(value) = std::env::var("GF2_BENCH_KARATSUBA_MIN_DEGREE") else {
        return "default".to_string();
    };
    let min_degree: usize = value
        .parse()
        .expect("GF2_BENCH_KARATSUBA_MIN_DEGREE is a degree");
    let mut selectors = CoreSelectors::CONSERVATIVE;
    let polynomial = &selectors.polynomial;
    selectors.polynomial = PolynomialSelectors::new(
        min_degree,
        polynomial.karatsuba_max_out_len(),
        polynomial.div_rem_fast_min_len(),
        polynomial.subproduct_min_len(),
    )
    .expect("valid Karatsuba threshold");
    let id = ProfileId::parse("field-poly-crossover").expect("valid tuning profile id");
    let prepared =
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selectors))
            .expect("valid core tuning section")
            .build()
            .expect("valid compiled tuning profile");
    tuning::install(prepared).expect("polynomial tuning is unresolved at bench startup");
    format!("min_degree_{min_degree}")
}

fn bench_mul_crossover_field<F: FiniteField>(
    c: &mut Criterion,
    field: &str,
    arm: &str,
    mut coefficient: impl FnMut(usize, usize) -> F,
) {
    let mut group = c.benchmark_group(format!("field_poly_mul_schoolbook_karatsuba_{field}"));
    group.sample_size(20);

    for &n in &[9usize, 13, 17, 25, 33, 49, 65, 129] {
        let a = make_poly_from(n, |i| coefficient(i, 0));
        let b = make_poly_from(n, |i| coefficient(i, 1));
        let id = n.to_string();
        group.bench_with_input(BenchmarkId::new(arm, &id), &(&a, &b), |bh, (p, q)| {
            bh.iter(|| black_box(black_box(*p).mul(black_box(*q))));
        });
    }

    group.finish();
}

fn bench_mul_schoolbook_karatsuba(c: &mut Criterion) {
    let arm = karatsuba_min_degree_arm();

    bench_mul_crossover_field(c, "fp65537", &arm, |i, side| {
        F::new(((i as u64 * 104_729 + side as u64 * 65_537 + 1) % 65_536) + 1)
    });
    bench_mul_crossover_field(c, "gf256", &arm, |i, side| {
        Gf256::<Poly11d>::new((i as u8).wrapping_mul(73).wrapping_add(side as u8 + 1))
    });
    bench_mul_crossover_field(c, "gf65536", &arm, |i, side| {
        Gf2mWide::<1, DvbT2Degree16>::new([((i as u64 * 32_719 + side as u64) % 65_535) + 1])
    });
    bench_mul_crossover_field(c, "fp61", &arm, |i, side| {
        Fp61::new(i as u64 * 104_729 + side as u64 + 1)
    });
}

fn bench_batch_evaluate_field<F: FiniteField>(
    c: &mut Criterion,
    field: &str,
    cells: &[(usize, usize)],
    mut coefficient: impl FnMut(usize) -> F,
    mut point: impl FnMut(usize) -> F,
) {
    let mut group = c.benchmark_group(format!("field_poly_batch_evaluate_{field}"));
    group.sample_size(20);

    for &(n, k) in cells {
        let poly = make_poly_from(n, &mut coefficient);
        let points = make_points_from(k, &mut point);
        let id = format!("n{n}_k{k}");

        group.bench_with_input(
            BenchmarkId::new("dispatcher", &id),
            &(&poly, &points),
            |b, (p, xs)| b.iter(|| black_box(p.batch_evaluate(black_box(xs)))),
        );
        group.bench_with_input(
            BenchmarkId::new("subproduct", &id),
            &(&poly, &points),
            |b, (p, xs)| {
                b.iter(|| black_box(batch_evaluate_subproduct(black_box(*p), black_box(*xs))))
            },
        );
        group.bench_with_input(
            BenchmarkId::new("naive", &id),
            &(&poly, &points),
            |b, (p, xs)| b.iter(|| black_box(p.eval_batch(black_box(xs)))),
        );
    }

    group.finish();
}

fn bench_batch_evaluate_other_fields(c: &mut Criterion) {
    // Points are scattered: consecutive values of a binary field span an
    // additive subspace, whose vanishing polynomial is sparse and lets the
    // tree skip most of its products.
    bench_batch_evaluate_field(
        c,
        "gf256",
        &[(1024, 64), (1024, 200), (4096, 64)],
        |i| Gf256::<Poly11d>::new((i as u8).wrapping_mul(73).wrapping_add(1)),
        |i| Gf256::<Poly11d>::new((i as u8).wrapping_mul(73).wrapping_add(29)),
    );
    bench_batch_evaluate_field(
        c,
        "gf65536",
        &[(1024, 64), (1024, 1024), (4096, 64)],
        |i| Gf2mWide::<1, DvbT2Degree16>::new([((i as u64 * 32_719) % 65_535) + 1]),
        |i| Gf2mWide::<1, DvbT2Degree16>::new([((i as u64 * 25_013) % 65_535) + 1]),
    );
    bench_batch_evaluate_field(
        c,
        "fp61",
        &[(1024, 64), (1024, 1024), (4096, 64)],
        |i| Fp61::new(i as u64 * 104_729 + 1),
        |i| Fp61::new(i as u64 * 1_000_003 + 1),
    );
}

criterion_group!(
    benches,
    bench_mul_schoolbook_karatsuba,
    bench_batch_evaluate,
    bench_batch_mul,
    bench_ntt_vs_karatsuba,
    bench_interpolate,
    bench_div_rem,
    bench_mul_unbalanced_fp65537,
    bench_batch_evaluate_other_fields,
);
criterion_main!(benches);

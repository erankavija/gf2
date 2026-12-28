//! Concurrency that forced panel schedules select, with the ordinary results.

use super::bit_products::{exactly, on_pool};
use super::*;
use crate::field::panel_gemm::{last_panel_evaluation_parallel, PanelCarrier};
use tower_fields::{Fq2Large, Fq3Fp31Beta11};

type Quintic = ConstQuotient<5, carriers::Gf243>;

/// $\mathbb{F}_{65537}[x]/(x^3 - 3)$, whose base has no byte residues. Its
/// product is defined although the modulus is reducible.
struct WordCubic;

impl ExtConfig for WordCubic {
    type BaseField = Fp<65537>;
    const NON_RESIDUE: Fp<65537> = Fp::<65537>::new(3);
}

/// The product, view product and update of an `m × k × n` shape, each with the
/// result of the generic product, then the executed route of the first.
fn run<F: ConstField + PanelCarrier>(
    routes: Routes,
    (m, k, n): (usize, usize, usize),
    threshold: PanelThreshold,
    element: impl Fn(u64) -> F,
) -> PanelRoute {
    let matrix = |rows: usize, cols: usize, factor: u64| {
        let data = (0..(rows * cols) as u64).map(|i| element(i * factor + 1));
        FieldMatrix::from_row_major(rows, cols, data.collect())
    };
    let (a, b) = (matrix(m, k, 7), matrix(k, n, 11));
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let predicted = panel_route(routes, &F::zero(), m, k, n, threshold);
    let check = |out: &FieldMatrix<F>, expected: &FieldMatrix<F>| {
        assert_eq!(out, expected, "{routes:?}");
        assert_eq!(last_panel_observation(), Some(predicted), "{routes:?}");
    };
    reset_panel_observation();
    let mut out = FieldMatrix::new(m, n, F::one());
    panel_gemm_into_view(routes, &a, &b, out.submat_mut(.., ..), threshold);
    check(&out, &expected);
    reset_panel_observation();
    panel_gemm_axpy_into_view(
        routes,
        F::one(),
        &a.submat(.., ..),
        &b.submat(.., ..),
        F::one(),
        out.submat_mut(.., ..),
        threshold,
    );
    let mut twice = expected.clone();
    twice += &expected;
    check(&out, &twice);
    reset_panel_observation();
    check(&panel_gemm(routes, &a, &b, threshold), &expected);
    predicted
}

fn concurrent(route: PanelRoute) -> bool {
    matches!(
        route,
        PanelRoute::Panels {
            concurrent: true,
            ..
        }
    )
}

fn quadratic(i: u64) -> Fq2Large {
    Fq2Large::new(Fp::new(i * 40_503 % 65_537), Fp::new(i % 65_537))
}

fn quintic(i: u64) -> Quintic {
    Quintic::new(std::array::from_fn(|t| Fp::new((i / 3 + i * t as u64) % 3)))
}

/// One group of three products, and groups of six and of three in one
/// product, whose smaller group streams above a minimum of three.
#[test]
fn base_products_follow_the_forced_minimum_and_grain() {
    let shape = (4, 1, 1);
    for workers in [1, 2, 3, 6] {
        on_pool(workers, || {
            for products in [1, 2, 3, 4, 6, 7, usize::MAX] {
                let schedule = PanelSchedule::AUTOMATIC
                    .with_min_products(exactly(products))
                    .with_recursive_grain(exactly(1));
                let routes = Routes::AUTOMATIC.with_panel_schedule(schedule);
                let least = products.max(2);
                let route = run(routes, shape, PanelThreshold::Karatsuba, quadratic);
                assert_eq!(concurrent(route), workers.min(3) >= least, "{schedule:?}");
                let route = run(routes, shape, PanelThreshold::Karatsuba, quintic);
                assert_eq!(concurrent(route), workers.min(6) >= least, "{schedule:?}");
            }
            for (chunks, admitted) in [(1, true), (4, true), (5, false)] {
                let schedule = PanelSchedule::AUTOMATIC.with_recursive_grain(exactly(chunks));
                let routes = Routes::AUTOMATIC.with_panel_schedule(schedule);
                let route = run(routes, shape, PanelThreshold::Karatsuba, quintic);
                assert_eq!(concurrent(route), workers > 1 && admitted, "{schedule:?}");
            }
        });
    }
}

/// Word residues batch their products under either transform. Byte residues
/// fuse both, so the limit also decides the batch.
#[test]
fn transforms_follow_the_forced_limit() {
    let shape = (3, 2, 5);
    for workers in [1, 3, 6] {
        on_pool(workers, || {
            for (bytes, pooled) in [(1, true), (usize::MAX, false)] {
                let schedule = PanelSchedule::AUTOMATIC.with_min_transform_bytes(exactly(bytes));
                let routes = Routes::AUTOMATIC.with_panel_schedule(schedule);
                let evaluation = PanelThreshold::EvaluationInterpolation;
                let word = |i: u64| {
                    let limb = |t: u64| Fp::new((i * 40_503 + t) % 65_537);
                    CubicExt::<WordCubic>::new(limb(0), limb(1), limb(2))
                };
                let route = run(routes, shape, evaluation, word);
                assert_eq!(concurrent(route), workers > 1);
                assert_eq!(
                    last_panel_evaluation_parallel(),
                    Some(workers > 1 && pooled),
                    "{schedule:?}"
                );
                let byte = |i: u64| {
                    let limb = |t: u64| Fp::new((i * 5 + t) % 31);
                    Fq3Fp31Beta11::new(limb(0), limb(1), limb(2))
                };
                let route = run(routes, shape, evaluation, byte);
                let PanelRoute::Panels { compact, .. } = route else {
                    panic!("expected evaluated panels");
                };
                assert_eq!(concurrent(route), workers > 1 && (pooled || !compact));
            }
        });
    }
}

#[test]
fn a_forced_schedule_batches_the_product() {
    let schedule = PanelSchedule::AUTOMATIC
        .with_recursive_grain(exactly(1))
        .with_min_transform_bytes(exactly(1));
    on_pool(6, || {
        for (routes, batched) in [
            (Routes::AUTOMATIC, false),
            (Routes::AUTOMATIC.with_panel_schedule(schedule), true),
        ] {
            let route = run(routes, (4, 1, 1), PanelThreshold::Karatsuba, quintic);
            assert_eq!(concurrent(route), batched);
        }
    });
}

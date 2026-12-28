//! Per-call scheduling and batch caps at the owned panel dispatch boundary.
#![cfg(all(feature = "parallel", feature = "tuning-profile"))]

#[path = "support/carrier_families.rs"]
mod carrier_families;
#[path = "support/panel_products.rs"]
#[allow(dead_code)]
mod panel_products;
#[path = "support/core_tuning.rs"]
mod support;
#[path = "support/tower_fields.rs"]
mod tower_fields;

use carrier_families::Gf243;
use gf2_core::field::matrix::{gemm, gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{
    last_panel_observation, reset_panel_observation, PanelAlgorithm, PanelCarrier, PanelRoute,
    PanelThreshold,
};
use gf2_core::field::ConstField;
use gf2_core::gfpn::ConstQuotient;
use gf2_core::reference::{self, Extent, KaratsubaFold, PanelBatchCap, PanelSchedule, Routes};
use gf2_core::tuning;
use std::num::NonZeroUsize;
use tower_fields::{Fq2Large, Fq3Fp31Beta11, Fq6Small};

type DegreeFive = ConstQuotient<5, Gf243>;

fn concurrent<F: ConstField + PanelCarrier>(
    routes: Routes,
    workers: usize,
    threshold: PanelThreshold,
) -> bool {
    concurrent_at::<F>(routes, workers, threshold, 4)
}

fn concurrent_at<F: ConstField + PanelCarrier>(
    routes: Routes,
    workers: usize,
    threshold: PanelThreshold,
    rows: usize,
) -> bool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .unwrap()
        .install(|| {
            let matrix = FieldMatrix::<F>::new(rows, 1, F::one());
            let one = FieldMatrix::<F>::identity(1);
            assert_eq!(
                reference::panel_gemm(routes, &matrix, &one, threshold),
                matrix
            );
            let route = reference::panel_route(routes, &F::one(), rows, 1, 1, threshold);
            assert_eq!(last_panel_observation(), Some(route));
            match route {
                PanelRoute::Panels { concurrent, .. } => concurrent,
                PanelRoute::Generic => panic!("expected forced panels"),
            }
        })
}

fn exact(value: usize) -> Extent {
    Extent::Exactly(value.try_into().unwrap())
}
fn capped(routes: Routes, cap: usize) -> Routes {
    routes.with_panel_batch_cap(PanelBatchCap::AtMost(NonZeroUsize::new(cap).unwrap()))
}

support::fresh_tuning_test!(
    threshold_counts_independent_products_and_workers,
    {
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_min_products(exact(4))
                .with_min_transform_bytes(exact(1)),
        );
        // Three independent products even with six workers.
        assert!(!concurrent::<Fq2Large>(
            routes,
            6,
            PanelThreshold::Karatsuba
        ));
        for workers in [1, 2, 3, 4, 6] {
            assert_eq!(
                concurrent::<Fq3Fp31Beta11>(
                    routes,
                    workers,
                    PanelThreshold::EvaluationInterpolation
                ),
                workers >= 4
            );
        }
    },
    grain_and_cap_admit_small_terminal_batches,
    {
        let routes = Routes::AUTOMATIC
            .with_panel_schedule(PanelSchedule::AUTOMATIC.with_recursive_grain(exact(1)));
        let [a, b] = carrier_families::degree_five_product(63, 65, 64);
        let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
        panel_products::each_pool(|| {
            let multiple_workers = rayon::current_num_threads() > 1;
            let automatic = degree_five(routes, &a, &b, multiple_workers);
            assert_eq!(automatic, generic);
            for cap in 1..=6 {
                assert_eq!(
                    degree_five(capped(routes, cap), &a, &b, multiple_workers && cap > 1),
                    automatic,
                    "cap {cap}",
                );
            }
        });
        assert!(!concurrent::<Fq6Small>(
            capped(routes, 4),
            6,
            PanelThreshold::Karatsuba
        ));
    },
    scoped_serial_cap_and_generic_finish,
    {
        let routes = capped(
            Routes::AUTOMATIC.with_panel_schedule(
                PanelSchedule::AUTOMATIC
                    .with_recursive_grain(exact(1))
                    .with_min_transform_bytes(exact(1)),
            ),
            1,
        );
        let [a, b] = carrier_families::degree_five_product(65, 64, 63);
        let general = routes.with_karatsuba_fold(KaratsubaFold::General);
        assert_eq!(
            degree_five(general, &a, &b, false),
            gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
        );
        for choice in [
            routes,
            Routes::AUTOMATIC
                .with_panel_schedule(PanelSchedule::AUTOMATIC.with_min_transform_bytes(exact(1))),
        ] {
            assert!(concurrent::<Fq2Large>(choice, 6, PanelThreshold::Karatsuba));
            assert!(concurrent::<Fq3Fp31Beta11>(
                choice,
                6,
                PanelThreshold::EvaluationInterpolation
            ));
        }
    },
    grain_boundary_and_effective_minimum,
    {
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_recursive_grain(exact(4))
                .with_min_products(exact(4)),
        );
        for workers in [2, 3, 6] {
            for rows in [3, 4, 5] {
                assert_eq!(
                    concurrent_at::<DegreeFive>(
                        capped(routes, 4),
                        workers,
                        PanelThreshold::Karatsuba,
                        rows
                    ),
                    workers >= 4 && rows >= 4
                );
            }
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .build()
            .unwrap()
            .install(|| {
                let [a, b] = carrier_families::degree_five_product(63, 65, 64);
                let automatic = degree_five(routes, &a, &b, true);
                for cap in [3, 4] {
                    assert_eq!(
                        degree_five(capped(routes, cap), &a, &b, cap == 4),
                        automatic,
                        "cap {cap}"
                    );
                }
            });
    },
    automatic_panel_batches_without_profile,
    {
        check_automatic_batch();
    },
    automatic_panel_batches_with_conservative_profile,
    {
        tuning::install(support::prepared_core(tuning::CoreTuning::CONSERVATIVE)).unwrap();
        check_automatic_batch();
    }
);

fn check_automatic_batch() {
    rayon::ThreadPoolBuilder::new()
        .num_threads(6)
        .build()
        .unwrap()
        .install(|| {
            let shape = (63, 65, 64);
            let [a, b] = carrier_families::degree_five_product(shape.0, shape.1, shape.2);
            let expected = panel_products::concurrent::<<DegreeFive as PanelCarrier>::Base>(
                Routes::AUTOMATIC,
                5,
                PanelAlgorithm::Karatsuba,
                shape,
            );
            let ordinary = gemm(&a, &b);
            let observed = last_panel_observation();
            assert_eq!(degree_five(Routes::AUTOMATIC, &a, &b, expected), ordinary);
            assert_eq!(last_panel_observation(), observed);
        });
}

fn degree_five(
    routes: Routes,
    a: &FieldMatrix<DegreeFive>,
    b: &FieldMatrix<DegreeFive>,
    concurrent: bool,
) -> FieldMatrix<DegreeFive> {
    let route = reference::panel_route(
        routes,
        &DegreeFive::zero(),
        a.rows(),
        a.cols(),
        b.cols(),
        PanelThreshold::Structural,
    );
    reset_panel_observation();
    let product = routes.on(a) * b;
    assert_eq!(last_panel_observation(), Some(route));
    assert!(
        matches!(route, PanelRoute::Panels { base_products: 15, concurrent: actual, .. } if actual == concurrent),
        "{routes:?} predicted {route:?}, expected concurrent={concurrent}",
    );
    product
}

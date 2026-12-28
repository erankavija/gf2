//! Per-call scheduling and installed batch caps at the owned panel dispatch boundary.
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
use gf2_core::field::matrix::{gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{
    last_panel_observation, PanelCarrier, PanelRoute, PanelThreshold,
};
use gf2_core::field::ConstField;
use gf2_core::gfpn::ConstQuotient;
use gf2_core::reference::{self, Extent, KaratsubaFold, PanelSchedule, Routes};
use gf2_core::tuning;
use tower_fields::{Fq2Large, Fq3Fp31Beta11, Fq6Small};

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
        let profile =
            support::prepared_core_json(r#"{"gemm":{"panel_parallel_batch_cap":4}}"#).unwrap();
        tuning::install(profile).unwrap();
        let routes = Routes::AUTOMATIC
            .with_panel_schedule(PanelSchedule::AUTOMATIC.with_recursive_grain(exact(1)));
        panel_products::each_pool(|| {
            degree_five(routes, 63, 65, 64, rayon::current_num_threads() > 1)
        });
        assert!(!concurrent::<Fq6Small>(
            routes,
            6,
            PanelThreshold::Karatsuba
        ));
    },
    installed_serial_cap_and_generic_finish,
    {
        support::install_serial_panel_batches();
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_recursive_grain(exact(1))
                .with_min_transform_bytes(exact(1)),
        );
        degree_five(
            routes.with_karatsuba_fold(KaratsubaFold::General),
            65,
            64,
            63,
            false,
        );
        assert!(concurrent::<Fq2Large>(routes, 6, PanelThreshold::Karatsuba));
        assert!(concurrent::<Fq3Fp31Beta11>(
            routes,
            6,
            PanelThreshold::EvaluationInterpolation
        ));
    },
    grain_boundary_and_effective_minimum,
    {
        type F = ConstQuotient<5, Gf243>;
        let profile =
            support::prepared_core_json(r#"{"gemm":{"panel_parallel_batch_cap":4}}"#).unwrap();
        tuning::install(profile).unwrap();
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_recursive_grain(exact(4))
                .with_min_products(exact(4)),
        );
        for workers in [2, 3, 6] {
            for rows in [3, 4, 5] {
                assert_eq!(
                    concurrent_at::<F>(routes, workers, PanelThreshold::Karatsuba, rows),
                    workers >= 4 && rows >= 4
                );
            }
        }
    }
);

fn degree_five(routes: Routes, m: usize, k: usize, n: usize, concurrent: bool) {
    type F = ConstQuotient<5, Gf243>;
    let [a, b] = carrier_families::degree_five_product(m, k, n);
    let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let product = routes.on(&a) * &b;
    assert_eq!(product, generic);
    let route = reference::panel_route(routes, &F::zero(), m, k, n, PanelThreshold::Structural);
    assert_eq!(last_panel_observation(), Some(route));
    assert!(
        matches!(route, PanelRoute::Panels { base_products: 15, concurrent: actual, .. } if actual == concurrent)
    );
}

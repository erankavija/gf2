//! Installed worker/product threshold at the owned panel dispatch boundary.
//! Profiles that force evaluation zero the operand threshold, which compact
//! evaluation also requires to share the pool.
#![cfg(all(feature = "parallel", feature = "tuning-profile"))]

#[path = "support/carrier_families.rs"]
mod carrier_families;
#[path = "common/mod.rs"]
mod common;
#[path = "support/panel_products.rs"]
#[allow(dead_code)]
mod panel_products;
#[path = "support/core_tuning.rs"]
mod support;

use carrier_families::Gf243;
use common::{Fq2Large, Fq3Fp31Beta11, Fq6Small};
use gf2_core::field::matrix::{gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{
    last_panel_observation, panel_route, PanelCarrier, PanelRoute, PanelThreshold,
};
use gf2_core::field::ConstField;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::ConstQuotient;
use gf2_core::reference::{KaratsubaFold, Routes};
use gf2_core::tuning;

fn concurrent<F: ConstField + PanelCarrier>(workers: usize, threshold: PanelThreshold) -> bool {
    concurrent_at::<F>(workers, threshold, 4)
}

fn concurrent_at<F: ConstField + PanelCarrier>(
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
            assert_eq!(gemm_with_panel_threshold(&matrix, &one, threshold), matrix);
            let route = panel_route(&F::one(), rows, 1, 1, threshold);
            assert_eq!(last_panel_observation(), Some(route));
            match route {
                PanelRoute::Panels { concurrent, .. } => concurrent,
                PanelRoute::Generic => panic!("expected forced panels"),
            }
        })
}

support::fresh_tuning_test!(
    installed_threshold_counts_independent_products_and_workers,
    {
        let profile = support::prepared_core_json(
            r#"{"gemm":{"panel_parallel_min_products":4,"panel_evaluation_min_operand_bytes":0}}"#,
        )
        .unwrap();
        tuning::install(profile).unwrap();
        // Three independent products even with six workers.
        assert!(!concurrent::<Fq2Large>(6, PanelThreshold::Karatsuba));
        for workers in [1, 2, 3, 4, 6] {
            assert_eq!(
                concurrent::<Fq3Fp31Beta11>(workers, PanelThreshold::EvaluationInterpolation),
                workers >= 4
            );
        }
    },
    installed_grain_and_cap_admit_small_terminal_batches,
    {
        let profile = support::prepared_core_json(
            r#"{"gemm":{"panel_parallel_batch_cap":4,"panel_parallel_min_vector_chunks":0}}"#,
        )
        .unwrap();
        tuning::install(profile).unwrap();
        panel_products::each_pool(|| {
            degree_five(
                Routes::AUTOMATIC,
                63,
                65,
                64,
                rayon::current_num_threads() > 1,
            )
        });
        assert!(!concurrent::<Fq6Small>(6, PanelThreshold::Karatsuba));
    },
    installed_serial_cap_and_generic_finish,
    {
        let profile = support::prepared_core_json(
            r#"{"gemm":{"panel_parallel_batch_cap":1,"panel_parallel_min_vector_chunks":0,"panel_evaluation_min_operand_bytes":0}}"#,
        )
        .unwrap();
        tuning::install(profile).unwrap();
        degree_five(
            Routes::AUTOMATIC.with_karatsuba_fold(KaratsubaFold::General),
            65,
            64,
            63,
            false,
        );
        assert!(concurrent::<Fq2Large>(6, PanelThreshold::Karatsuba));
        assert!(concurrent::<Fq3Fp31Beta11>(
            6,
            PanelThreshold::EvaluationInterpolation
        ));
    },
    installed_grain_boundary_and_effective_minimum,
    {
        type F = ConstQuotient<5, Gf243>;
        let profile = support::prepared_core_json(
            r#"{"gemm":{"panel_parallel_batch_cap":4,"panel_parallel_min_products":4,"panel_parallel_min_vector_chunks":4}}"#,
        )
        .unwrap();
        tuning::install(profile).unwrap();
        for workers in [2, 3, 6] {
            for rows in [3, 4, 5] {
                assert_eq!(
                    concurrent_at::<F>(workers, PanelThreshold::Karatsuba, rows),
                    workers >= 4 && rows >= 4
                );
            }
        }
    }
);

fn degree_five(routes: Routes, m: usize, k: usize, n: usize, concurrent: bool) {
    type F = ConstQuotient<5, Gf243>;
    let matrix = |r, c, salt| {
        let mut out = FieldMatrix::<F>::new(r, c, F::zero());
        for i in 0..r {
            for j in 0..c {
                out.set(
                    i,
                    j,
                    F::new(std::array::from_fn(|t| {
                        Fp::new(
                            ((i * i + 3 * j * j + i * j + t * t + t * (i + j) + salt) % 3) as u64,
                        )
                    })),
                );
            }
        }
        out
    };
    let a = matrix(m, k, 1);
    let b = matrix(k, n, 2);
    let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let (product, observed) = gf2_core::field::matrix::observe_gemm(|| routes.on(&a) * &b);
    if routes != Routes::AUTOMATIC {
        assert_eq!(observed.signed_fold(), Some(false));
    }
    assert_eq!(product, generic);
    let route = panel_route(&F::zero(), m, k, n, PanelThreshold::Structural);
    assert_eq!(last_panel_observation(), Some(route));
    assert!(
        matches!(route, PanelRoute::Panels { base_products: 15, concurrent: actual, .. } if actual == concurrent)
    );
}

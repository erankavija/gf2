//! Installed worker/product threshold at the owned panel dispatch boundary.
#![cfg(all(feature = "parallel", feature = "tuning-profile"))]

#[path = "common/mod.rs"]
mod common;
#[path = "support/core_tuning.rs"]
mod support;

use common::{Fq2Large, Fq3Fp31Beta11};
use gf2_core::field::matrix::{gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{
    last_panel_observation, panel_route, PanelCarrier, PanelRoute, PanelThreshold,
};
use gf2_core::field::ConstField;
use gf2_core::tuning;

fn concurrent<F: ConstField + PanelCarrier>(workers: usize, threshold: PanelThreshold) -> bool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .unwrap()
        .install(|| {
            let matrix = FieldMatrix::<F>::identity(4);
            assert_eq!(
                gemm_with_panel_threshold(&matrix, &matrix, threshold),
                matrix
            );
            let route = panel_route(&F::one(), 4, 4, 4, threshold);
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
        let profile =
            support::prepared_core_json(r#"{"gemm":{"panel_parallel_min_products":4}}"#).unwrap();
        tuning::install(profile).unwrap();
        // Three independent products even with six workers.
        assert!(!concurrent::<Fq2Large>(6, PanelThreshold::Karatsuba));
        for workers in [1, 2, 3, 4, 6] {
            assert_eq!(
                concurrent::<Fq3Fp31Beta11>(workers, PanelThreshold::EvaluationInterpolation),
                workers >= 4
            );
        }
    }
);

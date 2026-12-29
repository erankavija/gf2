//! Extent-dependent tuning at run time.
#![cfg(all(feature = "tuning-profile", feature = "test-support"))]

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::alg::m4rm::{
    m4rm_effective_schedule_observation, reset_m4rm_effective_schedule_observation,
    M4rmEffectiveScheduleObservation,
};
use gf2_core::matrix::{
    reset_transpose_effective_observation, transpose_effective_observation, BitMatrix,
    TransposeEffectiveObservation,
};
use gf2_core::tuning::{self, SectionResolution};

const MACRO_TILE_BLOCKS: usize = 2;

fn naive_multiply(lhs: &BitMatrix, rhs: &BitMatrix) -> BitMatrix {
    let mut out = BitMatrix::zeros(lhs.rows(), rhs.cols());
    for row in 0..lhs.rows() {
        for col in 0..rhs.cols() {
            let mut value = false;
            for inner in 0..lhs.cols() {
                value ^= lhs.get(row, inner) & rhs.get(inner, col);
            }
            out.set(row, col, value);
        }
    }
    out
}

support::fresh_tuning_test!(completed_extent_observations_report_consumed_values, {
    let profile = support::prepared_core_json(&format!(
        r#"{{
            "bit_matrix": {{
              "transpose_macro_tile_blocks": {MACRO_TILE_BLOCKS}
            }}
          }}"#
    ))
    .expect("the extent observation profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
    assert!(matches!(
        tuning::active().resolution,
        SectionResolution::Installed { .. }
    ));

    reset_transpose_effective_observation();
    assert_eq!(
        transpose_effective_observation(),
        TransposeEffectiveObservation::None
    );
    let simple = BitMatrix::random_seeded(63, 63, 0xa835_000f);
    let simple_transposed = simple.transpose();
    assert_eq!(
        transpose_effective_observation(),
        TransposeEffectiveObservation::Simple
    );
    assert_eq!(simple_transposed.transpose(), simple);

    reset_transpose_effective_observation();
    let matrix = BitMatrix::random_seeded(129, 129, 0xa835_0010);
    let transposed = matrix.transpose();
    assert_eq!(
        transpose_effective_observation(),
        TransposeEffectiveObservation::MacroTiled {
            macro_tile_blocks: MACRO_TILE_BLOCKS,
        }
    );
    assert_eq!(transposed.transpose(), matrix);

    use gf2_core::reference::{
        m4rm_multiply_serial, m4rm_schedule, Extent, M4rmShape, Routes, SkinnyOutput,
    };
    let exact = |n: usize| Extent::Exactly(n.try_into().unwrap());
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(exact(6))
        .with_table_count(exact(5))
        .with_row_block(exact(11));
    let routes = Routes::AUTOMATIC
        .with_m4rm(shape)
        .with_skinny_output(SkinnyOutput::Baseline);
    for (index, n) in [512, 1024, 2048, 4096].into_iter().enumerate() {
        let route = m4rm_schedule(routes, 64, n);
        reset_m4rm_effective_schedule_observation();
        assert_eq!(
            m4rm_effective_schedule_observation(),
            M4rmEffectiveScheduleObservation::None
        );
        let lhs = BitMatrix::random_seeded(1, 64, 0xa835_0011 + index as u64);
        let rhs = BitMatrix::random_seeded(64, n, 0xa835_0021 + index as u64);
        assert_eq!(
            m4rm_multiply_serial(routes, &lhs, &rhs),
            naive_multiply(&lhs, &rhs)
        );
        assert_eq!(
            m4rm_effective_schedule_observation(),
            M4rmEffectiveScheduleObservation::Completed(route)
        );
    }
});

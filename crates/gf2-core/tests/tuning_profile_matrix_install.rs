//! Transpose geometry under omitted, partial and explicit `bit_matrix`
//! profiles. Each case installs one profile in a fresh process, then checks
//! the production `transpose_route` reporter against the traversal
//! `BitMatrix::transpose` completes, on every block lane this host runs.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::matrix::{
    reset_transpose_effective_observation, transpose_effective_observation, transpose_route,
    BitMatrix, TransposeEffectiveObservation, TransposeRoute,
};
use gf2_core::tuning;
use gf2_kernels_simd::transpose::{lane, Transpose64x64Fn, TransposeLane};

const DIMS: [usize; 8] = [0, 1, 63, 64, 65, 127, 128, 129];

/// The tile edge in 64×64 blocks whose output rows, one cache line per row
/// of each block column, fill the first-level data cache.
fn structural_tile() -> usize {
    let caches = tuning::host_caches();
    (caches.l1d / (64 * caches.line.max(1))).max(1)
}

/// One tile covering the whole block grid is the simple traversal.
fn expected_route(tile: usize, row_blocks: usize, col_blocks: usize) -> TransposeRoute {
    if row_blocks.max(col_blocks) <= tile {
        TransposeRoute::Simple
    } else {
        TransposeRoute::MacroTiled {
            macro_tile_blocks: tile,
        }
    }
}

fn lanes() -> Vec<(&'static str, Transpose64x64Fn)> {
    TransposeLane::ALL
        .into_iter()
        .filter_map(|candidate| {
            let mut kernel = lane(candidate);
            if cfg!(feature = "simd") {
                kernel = Some(gf2_kernels_simd::contract::require_detected("avx2", kernel));
            }
            kernel.map(|kernel| (candidate.name(), kernel))
        })
        .collect()
}

/// Shapes at the word boundaries and, for a small tile, the rectangles that
/// cross the tile edge on one axis only.
fn shapes(tile: usize) -> Vec<(usize, usize)> {
    let mut shapes: Vec<_> = DIMS
        .iter()
        .flat_map(|&rows| DIMS.iter().map(move |&cols| (rows, cols)))
        .collect();
    if tile <= 16 {
        let edge = 64 * tile;
        for (rows, cols) in [
            (edge, edge),
            (edge + 1, 1),
            (1, edge + 1),
            (edge + 1, 65),
            (65, edge + 1),
            (edge + 1, edge + 1),
        ] {
            shapes.push((rows, cols));
        }
    }
    shapes
}

fn assert_geometry(tile: usize) {
    let past = tile.saturating_add(1);
    for (rows, cols) in [(tile, tile), (past, 1), (1, past), (past, past), (1, 1)] {
        assert_eq!(
            transpose_route(rows, cols),
            expected_route(tile, rows, cols),
            "reporter at {rows}x{cols} blocks"
        );
    }

    for (index, (rows, cols)) in shapes(tile).into_iter().enumerate() {
        let matrix = BitMatrix::random_seeded(rows, cols, 0x7bf8_4e77_0000 + index as u64);
        let route = transpose_route(rows.div_ceil(64), cols.div_ceil(64));
        let visited = match route {
            _ if rows == 0 || cols == 0 => TransposeEffectiveObservation::None,
            TransposeRoute::Simple => TransposeEffectiveObservation::Simple,
            TransposeRoute::MacroTiled { macro_tile_blocks } => {
                TransposeEffectiveObservation::MacroTiled { macro_tile_blocks }
            }
        };
        for (name, kernel) in lanes() {
            let case = format!("{name}: {rows}x{cols}");
            reset_transpose_effective_observation();
            let transposed = matrix.transpose_with_block_kernel(kernel);
            assert_eq!(transpose_effective_observation(), visited, "{case}");
            assert_eq!((transposed.rows(), transposed.cols()), (cols, rows));
            for row in 0..rows {
                for col in 0..cols {
                    assert_eq!(transposed.get(col, row), matrix.get(row, col), "{case}");
                }
            }
            if rows % 64 != 0 {
                for row in 0..cols {
                    let tail = transposed.row_words(row).last().unwrap();
                    assert_eq!(tail >> (rows % 64), 0, "{case}: row {row}");
                }
            }
            assert_eq!(
                transposed.transpose_with_block_kernel(kernel),
                matrix,
                "{case}"
            );
            assert_eq!(transposed, matrix.transpose(), "{case}");
        }
    }

    for (index, &(rows, inner, cols)) in [(65, 129, 63), (129, 64, 1), (1, 127, 129)]
        .iter()
        .enumerate()
    {
        let lhs = BitMatrix::random_seeded(rows, inner, 0x7bf8_4e77_1000 + index as u64);
        let rhs = BitMatrix::random_seeded(inner, cols, 0x7bf8_4e77_2000 + index as u64);
        assert_eq!(
            (&lhs * &rhs).transpose(),
            &rhs.transpose() * &lhs.transpose(),
            "{rows}x{inner} * {inner}x{cols}"
        );
    }
}

fn install(body: &str) {
    let profile = support::prepared_core_json(body).expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
}

support::fresh_tuning_test!(
    omitted_family_derives_tile_and_entry_from_the_cache,
    {
        install(r#"{"gemm":{"panel_workspace_retention_bytes":3}}"#);
        assert_geometry(structural_tile());
    },
    partial_family_derives_tile_and_entry_from_the_cache,
    {
        install(r#"{"bit_matrix":{}}"#);
        assert_geometry(structural_tile());
    },
    explicit_tile_sets_entry_on_both_axes,
    {
        install(r#"{"bit_matrix":{"transpose_macro_tile_blocks":2}}"#);
        assert_geometry(2);
    },
    single_block_tile_tiles_every_multi_block_matrix,
    {
        install(r#"{"bit_matrix":{"transpose_macro_tile_blocks":1}}"#);
        assert_geometry(1);
    },
    unbounded_tile_takes_the_simple_traversal,
    {
        install(&format!(
            r#"{{"bit_matrix":{{"transpose_macro_tile_blocks":{}}}}}"#,
            usize::MAX
        ));
        assert_geometry(usize::MAX);
    }
);

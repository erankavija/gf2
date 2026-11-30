//! The Gray-table argument contract, run over every builder in the
//! workspace: the kernel crate's portable reference and its specialized
//! builders ([`kernel_builders`]), and the matrix-level
//! [`build_gray_table_flat`] at one stride per route it takes. The reference
//! is always present, so the list is never empty.

use gf2_core::alg::m4rm::build_gray_table_flat;
use gf2_core::kernels::ops::resolve_xor_inplace;
use gf2_core::matrix::BitMatrix;
use gf2_kernels_simd::m4rm::contract::{assert_contract, kernel_builders, Builder};
use std::panic::catch_unwind;

/// [`build_gray_table_flat`] in the call shape of the contract: the panel
/// becomes the rows of a `valid_rows × 64 * stride_words` matrix and
/// `table_size`, a power of two, the block of `log2(table_size)` rows from
/// row 0. Rows the matrix lacks are absent, as `valid_rows` makes them.
fn matrix_level(
    buffer: &mut [u64],
    panel: &[u64],
    stride_words: usize,
    table_size: usize,
    valid_rows: usize,
) {
    assert!(table_size.is_power_of_two(), "adapter: power-of-two tables");
    let columns = 64 * stride_words;
    let mut matrix = BitMatrix::zeros(valid_rows, columns);
    for row in 0..valid_rows {
        for column in 0..columns {
            let word = panel[row * stride_words + column / 64];
            matrix.set(row, column, word >> (column % 64) & 1 == 1);
        }
    }
    let k_block = table_size.trailing_zeros() as usize;
    let xor = resolve_xor_inplace(stride_words);
    build_gray_table_flat(&matrix, 0, k_block, columns, buffer, xor);
}

/// One stride per route of [`build_gray_table_flat`]: the two specialized
/// SIMD builders (4, 8), the two-tile walk (16), whole tiles (24, 32), a
/// partial last tile (1, 5, 20) and the walk beyond four tiles (40).
const MATRIX_LEVEL_STRIDES: [usize; 9] = [1, 4, 5, 8, 16, 20, 24, 32, 40];

#[test]
fn every_gray_table_builder_answers_the_contract() {
    let mut builders = kernel_builders();
    builders.extend(MATRIX_LEVEL_STRIDES.map(|stride_words| Builder {
        label: format!("build_gray_table_flat, stride {stride_words}"),
        panic_prefix: "build_gray_table_flat",
        stride_words,
        takes_sizes: false,
        build: &matrix_level,
    }));
    assert_contract(&builders);
}

#[test]
fn a_block_of_word_size_rows_is_rejected() {
    let matrix = BitMatrix::zeros(1, 64);
    let outcome = catch_unwind(|| {
        let mut buffer = vec![0u64; 2];
        build_gray_table_flat(
            &matrix,
            0,
            usize::BITS as usize,
            64,
            &mut buffer,
            resolve_xor_inplace(1),
        );
    });
    let payload = outcome.expect_err("a table of 2^64 entries was accepted");
    let message = payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    assert!(
        message.starts_with("build_gray_table_flat") && message.contains("overflows usize"),
        "panicked with {message:?}"
    );
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod avx2 {
    use gf2_core::kernels::backend::contract::{assert_each, Implementation};
    use gf2_kernels_simd::m4rm::contract::kernel_builders;
    use gf2_kernels_simd::LogicalFns;

    /// The bundle the host's AVX2 detection publishes.
    ///
    /// # Panics
    ///
    /// Panics without AVX2: the wrapper argument checks have no portable
    /// reference to assert against.
    fn detected() -> Vec<Implementation<LogicalFns>> {
        let found: Vec<_> = gf2_kernels_simd::detect()
            .map(|bundle| Implementation::new("avx2", bundle))
            .into_iter()
            .collect();
        assert!(
            !found.is_empty(),
            "precondition: the host reports AVX2; the AVX2 wrapper checks have no portable reference to run instead"
        );
        found
    }

    /// The Gray-table builders of `stride`: the portable reference and, with
    /// AVX2, the specialized builder.
    fn builders_of(
        stride: usize,
    ) -> Vec<Implementation<gf2_kernels_simd::m4rm::contract::Builder<'static>>> {
        kernel_builders()
            .into_iter()
            .filter(|builder| builder.stride_words == stride)
            .map(|builder| Implementation::new(builder.label.clone(), builder))
            .collect()
    }

    #[test]
    #[should_panic(expected = "table_buffer must cover")]
    fn test_m4rm_tile8x4_wrapper_panics_on_invalid_table() {
        assert_each(&detected(), |fns| {
            let mut c_block = vec![0u64; 8 * 16];
            let table = vec![0u64; 16];
            let idx = [0, 1, 2, 3, 4, 5, 6, 7];
            (fns.m4rm_tile8x4_fn)(&mut c_block, 16, 0, &table, &idx);
        });
    }

    #[test]
    #[should_panic(expected = "src must contain at least 16 words")]
    fn test_m4rm_gray_xor16_wrapper_panics_on_short_src() {
        assert_each(&detected(), |fns| {
            let mut acc = [[0u64; 8]; 2];
            let src = [0u64; 15];
            (fns.m4rm_gray_xor16_fn)(&mut acc, &src);
        });
    }

    fn pseudo_panel(rows: usize, stride: usize, seed: u64) -> Vec<u64> {
        let mut s = seed | 1;
        let mut out = vec![0u64; rows * stride];
        for v in out.iter_mut() {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            *v = s;
        }
        out
    }

    #[test]
    fn test_m4rm_gray_build4_matches_scalar() {
        let stride = 4;
        assert_each(&builders_of(stride), |builder| {
            for valid_rows in 1..=8usize {
                let table_size = 1usize << valid_rows;
                let panel = pseudo_panel(valid_rows, stride, 0xA53C_9E11 ^ valid_rows as u64);
                let mut expected = vec![0u64; table_size * stride];
                gf2_kernels_simd::m4rm_gray_build_scalar(
                    &mut expected,
                    &panel,
                    stride,
                    table_size,
                    valid_rows,
                );
                let mut got = vec![0u64; table_size * stride];
                (builder.build)(&mut got, &panel, stride, table_size, valid_rows);
                assert_eq!(got, expected, "stride4 build mismatch at k={valid_rows}");
            }
        });
    }

    #[test]
    fn test_m4rm_gray_build8_matches_scalar() {
        let stride = 8;
        assert_each(&builders_of(stride), |builder| {
            for valid_rows in 1..=8usize {
                let table_size = 1usize << valid_rows;
                let panel = pseudo_panel(valid_rows, stride, 0x71B2_44DD ^ valid_rows as u64);
                let mut expected = vec![0u64; table_size * stride];
                gf2_kernels_simd::m4rm_gray_build_scalar(
                    &mut expected,
                    &panel,
                    stride,
                    table_size,
                    valid_rows,
                );
                let mut got = vec![0u64; table_size * stride];
                (builder.build)(&mut got, &panel, stride, table_size, valid_rows);
                assert_eq!(got, expected, "stride8 build mismatch at k={valid_rows}");
            }
        });
    }

    #[test]
    #[should_panic(expected = "m4rm_gray_build4: stride_words must be 4")]
    fn test_m4rm_gray_build4_rejects_wrong_stride() {
        assert_each(&detected(), |fns| {
            let mut buf = vec![0u64; 8];
            let panel = vec![0u64; 8];
            (fns.m4rm_gray_build4_fn)(&mut buf, &panel, 8, 2, 1);
        });
    }
}

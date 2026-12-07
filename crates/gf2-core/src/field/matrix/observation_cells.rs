use std::cell::Cell;
use std::thread::LocalKey;

#[cfg(any(test, feature = "test-support"))]
use super::GemmObservation;

struct Restore<T: Copy + 'static>(&'static LocalKey<Cell<T>>, T);

impl<T: Copy> Drop for Restore<T> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

// `always` cells exist in every build; the rest, like the GEMM frame, only
// with test support.
macro_rules! observation_cells {
    (
        $frame:path;
        always { $($always:path;)* }
        observed { $($(#[$attr:meta])* $cell:path;)* }
    ) => {
        /// Runs a task in a fresh GEMM frame and restores its enclosing frame
        /// even on unwind.
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) fn isolate_gemm_observation<R>(f: impl FnOnce() -> R) -> (R, GemmObservation) {
            let _enclosing = Restore(&$frame, $frame.replace(GemmObservation::default()));
            let result = f();
            (result, $frame.get())
        }

        #[cfg(feature = "parallel")]
        pub(super) fn discard_observations<R>(region: impl FnOnce() -> R) -> R {
            $(let _saved = Restore(&$always, $always.get());)*
            #[cfg(any(test, feature = "test-support"))]
            return {
                $(
                    $(#[$attr])*
                    let _saved = Restore(&$cell, $cell.get());
                )*
                isolate_gemm_observation(region).0
            };
            #[cfg(not(any(test, feature = "test-support")))]
            region()
        }

        #[cfg(test)]
        const OBSERVATION_CELLS: &[&str] = &[
            stringify!($frame),
            $(stringify!($always),)*
            $(stringify!($cell)),*
        ];
    };
}

observation_cells! {
    super::GEMM_OBSERVATION;
    always {
        crate::field::expr::KC_GEMM;
        crate::field::expr::KC_GEMM_BETA;
        crate::field::expr::KC_GEMM_TA;
        crate::field::expr::KC_GEMM_TA_BETA;
        crate::field::expr::KC_AXPY;
        crate::field::expr::KC_SCALE;
        crate::field::expr::KC_NEG;
        crate::field::expr::KC_COPY;
    }
    observed {
        crate::alg::m4rm::M4RM_TILED_EFFECTIVE_OBSERVATION;
        crate::alg::m4rm::M4RM_EFFECTIVE_SCHEDULE_OBSERVATION;
        #[cfg(all(test, feature = "parallel"))]
        crate::alg::m4rm::USED_PARALLEL_ROW_STRIPS;
        crate::compute::field::LAST_EFFECTIVE_SOA_CHUNK;
        super::LAST_GEMM_AXPY_DISPATCH_ROUTE;
        #[cfg(test)]
        crate::field::packed_powers::TABLE_REQUESTS;
        #[cfg(not(verify_lean))]
        crate::field::panel_gemm::LAST_PANEL;
        #[cfg(not(verify_lean))]
        crate::field::panel_gemm::LAST_PANEL_EVALUATION_PARALLEL;
        crate::field::ple::MAX_EFFECTIVE_PANEL_DISPATCH_COLS;
        crate::field::ple::LAST_EFFECTIVE_PLE_BASE_ROUTE;
        #[cfg(test)]
        crate::field::sparse_matrix::log_products::MATVEC_COORDINATES;
        #[cfg(test)]
        crate::field::sparse_matrix::log_products::MATMAT_DECODER;
        #[cfg(test)]
        crate::field::sparse_matrix::log_products::MATMUL_TABLE;
        crate::field::triangular::LAST_EFFECTIVE_TRSM_PANEL_ROWS;
        crate::field::triangular::LAST_EFFECTIVE_TRIANGULAR_ROUTE;
        crate::field::vec::MAX_EFFECTIVE_DOT_CHUNK_LEN;
        #[cfg(test)]
        crate::field::winograd::WINOGRAD_SPLITS;
        crate::gf2m::byte_table::LAST_GF256_TABLE_LANE;
        crate::gf2m::byte_table::LAST_GF256_GEMM_ROUTE;
        crate::gf2m::newton_john::observation::LAST;
        crate::gf2m::wide::LAST_CLMUL_WIDE_LANE;
        crate::matrix::TRANSPOSE_EFFECTIVE_OBSERVATION;
        crate::residual_shift::LAST_ROUTE;
    }
}

#[cfg(test)]
mod tests {
    use super::OBSERVATION_CELLS;
    use std::{fs, path::Path};

    const EXEMPT_CELLS: &[&str] = &[
        "ARRAY_BYTE_LIMIT",           // Test input limit for sparse I/O.
        "CLASSICAL",                  // Scoped GF(256) eligibility override.
        "FIELD",                      // Shared field fixture for polynomial tests.
        "FIELDMATRIX_NEW_COUNT",      // Worker-wide allocation tally across its tasks.
        "FORCE_SCALAR",               // Test forces the scalar block GEMM route.
        "FORCE_SCALAR_BYTE_GEMM",     // Test forces the scalar byte GEMM route.
        "GEMM_SMALL_A_SCRATCH",       // Reusable packed left operand.
        "GEMM_SMALL_BT_SCRATCH",      // Reusable packed right transpose.
        "GEMM_SMALL_OUT_SCRATCH",     // Reusable byte GEMM output.
        "SMALL_X_SCRATCH",            // Reusable packed input vector.
        "SMALL_OUT_SCRATCH",          // Reusable packed output vector.
        "GEMM_SMALL_F32_A_SCRATCH",   // Reusable widened left operand.
        "GEMM_SMALL_F32_BT_SCRATCH",  // Reusable widened right transpose.
        "MEDIUM_A_SCRATCH",           // Reusable packed left operand.
        "GEMM_MEDIUM_BT_SCRATCH",     // Reusable packed right transpose.
        "MEDIUM_OUT_SCRATCH",         // Reusable packed GEMM output.
        "GEMM_MEDIUM_F64_A_SCRATCH",  // Reusable widened left operand.
        "GEMM_MEDIUM_F64_BT_SCRATCH", // Reusable widened right transpose.
        "GEMM_M31_A_SCRATCH",         // Reusable Mersenne GEMM left operand.
        "GEMM_M31_B_SCRATCH",         // Reusable Mersenne GEMM right operand.
        "GEMM_M31_OUT_SCRATCH",       // Reusable Mersenne GEMM output.
        "INV_COUNT",                  // Local arithmetic tally for serial batch tests.
        "MUL_COUNT",                  // Local arithmetic tally for serial batch tests.
        "MULTI_WAVE_BASE_BATCH",      // Scoped input to base product dispatch.
        "RETAINED_WORKSPACE",         // Retained panel buffers and packed-power cache.
        "SCRATCH",                    // Reusable wide Karatsuba workspace.
    ];

    fn collect_thread_local_statics(dir: &Path, names: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_thread_local_statics(&path, names);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(path).unwrap();
                // Match `static NAME:` within each balanced macro block.
                let source = source
                    .lines()
                    .map(|line| line.split("//").next().unwrap())
                    .collect::<Vec<_>>()
                    .join("\n");
                for rest in source.split(concat!("thread_local", "!")).skip(1) {
                    let rest = rest.trim_start().strip_prefix('{').unwrap();
                    let mut depth = 1;
                    let end = rest
                        .match_indices(['{', '}'])
                        .find_map(|(index, brace)| {
                            depth += if brace == "{" { 1 } else { -1 };
                            (depth == 0).then_some(index)
                        })
                        .unwrap();
                    let block = &rest[..end];
                    for (start, keyword) in block.match_indices("static") {
                        if block[..start].ends_with('\'') {
                            continue;
                        }
                        let after = &block[start + keyword.len()..];
                        let Some(after) = after.strip_prefix(char::is_whitespace) else {
                            continue;
                        };
                        let after = after.trim_start();
                        let name_len = after
                            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                            .unwrap_or(after.len());
                        if name_len != 0 && after[name_len..].trim_start().starts_with(':') {
                            names.push(after[..name_len].to_owned());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_thread_local_static_is_classified() {
        let mut actual = Vec::new();
        collect_thread_local_statics(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut actual,
        );
        actual.sort_unstable();
        let mut expected: Vec<_> = OBSERVATION_CELLS
            .iter()
            .map(|path| path.rsplit("::").next().unwrap())
            .chain(EXEMPT_CELLS.iter().copied())
            .collect();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }
}

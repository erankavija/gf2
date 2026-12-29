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
// with test support. Each cell names how a region's records fold into the
// enclosing value: `sum` counters add, `max` takes the larger, `or` sets a
// flag, and a `last(neutral)` record replaces the enclosing one when the
// region wrote anything other than `neutral`, which no record write produces.
macro_rules! observation_cells {
    (@neutral sum) => { Default::default() };
    (@neutral max) => { 0 };
    (@neutral or) => { false };
    (@neutral last $neutral:expr) => { $neutral };
    (@merge sum, $enclosing:expr, $recorded:expr, $neutral:expr) => { $enclosing + $recorded };
    (@merge max, $enclosing:expr, $recorded:expr, $neutral:expr) => { $enclosing.max($recorded) };
    (@merge or, $enclosing:expr, $recorded:expr, $neutral:expr) => { $enclosing | $recorded };
    (@merge last, $enclosing:expr, $recorded:expr, $neutral:expr) => {
        if $recorded == $neutral { $enclosing } else { $recorded }
    };
    (
        $frame:path;
        always { $($always_rule:ident $always:path;)* }
        observed { $($(#[$attr:meta])* $rule:ident $(($neutral:expr))? $cell:path;)* }
    ) => {
        /// Runs a task in a fresh GEMM frame and restores its enclosing frame
        /// even on unwind.
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) fn isolate_gemm_observation<R>(f: impl FnOnce() -> R) -> (R, GemmObservation) {
            let _enclosing = Restore(&$frame, $frame.replace(GemmObservation::default()));
            let result = f();
            (result, $frame.get())
        }

        /// Runs `f` with every observation cell at its neutral start and
        /// restores the enclosing values even on unwind. Returns `f`'s result
        /// and a merge that folds what `f` recorded into the cells of the
        /// thread that calls it, by each cell's rule; the GEMM frame folds by
        /// `GemmObservation::merge`.
        #[cfg(feature = "parallel")]
        pub(crate) fn isolate_observations<R>(
            f: impl FnOnce() -> R,
        ) -> (R, impl FnOnce() + Send) {
            $(
                let _enclosing =
                    Restore(&$always, $always.replace(observation_cells!(@neutral $always_rule)));
            )*
            $(
                #[cfg(any(test, feature = "test-support"))]
                $(#[$attr])*
                let _enclosing = Restore(
                    &$cell,
                    $cell.replace(observation_cells!(@neutral $rule $($neutral)?)),
                );
            )*
            #[cfg(any(test, feature = "test-support"))]
            let _enclosing = Restore(&$frame, $frame.replace(GemmObservation::default()));
            let result = f();
            let merge = || {};
            $(
                let merge = {
                    let recorded = $always.get();
                    move || {
                        merge();
                        $always.set(observation_cells!(
                            @merge $always_rule,
                            $always.get(),
                            recorded,
                            observation_cells!(@neutral $always_rule)
                        ));
                    }
                };
            )*
            $(
                #[cfg(any(test, feature = "test-support"))]
                $(#[$attr])*
                let merge = {
                    let recorded = $cell.get();
                    move || {
                        merge();
                        $cell.set(observation_cells!(
                            @merge $rule,
                            $cell.get(),
                            recorded,
                            observation_cells!(@neutral $rule $($neutral)?)
                        ));
                    }
                };
            )*
            #[cfg(any(test, feature = "test-support"))]
            let merge = {
                let recorded = $frame.get();
                move || {
                    merge();
                    let mut merged = $frame.get();
                    merged.merge(recorded);
                    $frame.set(merged);
                }
            };
            (result, merge)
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
        sum crate::field::expr::KC_GEMM;
        sum crate::field::expr::KC_GEMM_BETA;
        sum crate::field::expr::KC_GEMM_TA;
        sum crate::field::expr::KC_GEMM_TA_BETA;
        sum crate::field::expr::KC_AXPY;
        sum crate::field::expr::KC_SCALE;
        sum crate::field::expr::KC_NEG;
        sum crate::field::expr::KC_COPY;
    }
    observed {
        // The `None` variants are written only by resets.
        last(crate::alg::m4rm::M4rmEffectiveScheduleObservation::None)
            crate::alg::m4rm::M4RM_EFFECTIVE_SCHEDULE_OBSERVATION;
        last(None) crate::alg::m4rm::M4RM_ROW_STRIPS;
        #[cfg(test)]
        sum crate::field::charpoly::KELLER_GEHRIG_ATTEMPTS;
        last(None) crate::compute::field::LAST_EFFECTIVE_SOA_CHUNK;
        last(None) crate::compute::field::LAST_EFFECTIVE_SOA_PARTITIONS;
        last(None) super::LAST_GEMM_AXPY_DISPATCH_ROUTE;
        #[cfg(test)]
        sum crate::gfpn::quotient::POLICY_READS;
        #[cfg(test)]
        sum crate::gfpn::quotient::HANDLE_COMPARISONS;
        #[cfg(not(verify_lean))]
        last(None) crate::field::panel_gemm::LAST_PANEL;
        #[cfg(not(verify_lean))]
        last(None) crate::field::panel_gemm::LAST_PANEL_EVALUATION_PARALLEL;
        max crate::field::ple::MAX_EFFECTIVE_PANEL_DISPATCH_COLS;
        last(None) crate::field::ple::LAST_EFFECTIVE_PLE_BASE_ROUTE;
        #[cfg(test)]
        last(None) crate::field::sparse_matrix::log_products::LOG_PACK_STRIPS;
        #[cfg(test)]
        last(None) crate::field::sparse_matrix::log_products::MATVEC_COORDINATES;
        #[cfg(test)]
        last(None) crate::field::sparse_matrix::log_products::MATMAT_DECODER;
        #[cfg(test)]
        last(None) crate::field::sparse_matrix::log_products::MATMAT_BLOCK;
        #[cfg(test)]
        or crate::field::sparse_matrix::log_products::MATMUL_TABLE;
        #[cfg(all(test, not(verify_lean)))]
        last(None) crate::field::sparse_matrix::MATMUL_PACKED;
        last(None) crate::field::sparse_matrix::row_split::SPARSE_ROW_STRIPS;
        #[cfg(all(test, not(verify_lean)))]
        last(None) crate::field::sparse_matrix::SPARSE_CARRIER;
        last(None) crate::field::triangular::LAST_EFFECTIVE_TRSM_PANEL_ROWS;
        last(None) crate::field::triangular::LAST_EFFECTIVE_TRIANGULAR_ROUTE;
        sum crate::field::triangular::PACKED_TRIANGULAR_RUNS;
        max crate::field::vec::MAX_EFFECTIVE_DOT_CHUNK_LEN;
        #[cfg(test)]
        sum crate::field::winograd::WINOGRAD_SPLITS;
        #[cfg(test)]
        sum crate::field::resources::TABLE_OBSERVATIONS;
        #[cfg(test)]
        sum crate::gf2m::newton_john::ROW_TABLE_BUILDS;
        last(None) crate::gf2m::byte_table::LAST_GF256_TABLE_LANE;
        last(None) crate::gf2m::byte_table::LAST_GF256_GEMM_ROUTE;
        last(None) crate::gf2m::newton_john::observation::LAST;
        last(None) crate::gf2m::LAST_WORD_DOT_LANE;
        #[cfg(test)]
        sum crate::gf2m::WORD_DOT_RUNS;
        last(None) crate::gf2m::wide::LAST_CLMUL_WIDE_LANE;
        last(crate::matrix::TransposeEffectiveObservation::None)
            crate::matrix::TRANSPOSE_EFFECTIVE_OBSERVATION;
        #[cfg(test)]
        sum crate::kernels::ops::SCALAR_BINDINGS;
        #[cfg(test)]
        sum crate::kernels::ops::SIMD_BINDINGS;
        last(None) crate::residual_shift::LAST_ROUTE;
    }
}

#[cfg(test)]
mod tests {
    use super::OBSERVATION_CELLS;
    use std::{fs, path::Path};

    const EXEMPT_CELLS: &[&str] = &[
        "ARRAY_BYTE_LIMIT",        // Test input limit for sparse I/O.
        "CHECKOUTS",               // Monotone tally of workspace part checkouts.
        "CLASSICAL",               // Scoped GF(256) eligibility override.
        "FIELD",                   // Shared field fixture for polynomial tests.
        "FIELDMATRIX_NEW_COUNT",   // Worker-wide allocation tally across its tasks.
        "FORCE_SCALAR",            // Test forces the scalar block GEMM route.
        "FORCE_SCALAR_BYTE_GEMM",  // Test forces the scalar byte GEMM route.
        "OMIT_GEMM_LOAN",          // Test mode that withholds the lent GEMM part.
        "SMALL_SCRATCH",           // Reusable packed input and output vectors.
        "NESTED_LOAN",             // Buffers of the nested loan test.
        "BYTE_BINDINGS",           // Per-thread references to shared modulus tables.
        "WORD_SCRATCH",            // Reusable word-prime matvec planes and residues.
        "INV_COUNT",               // Local arithmetic tally for serial batch tests.
        "MUL_COUNT",               // Local arithmetic tally for serial batch tests.
        "BASE_BATCH",              // Scoped input to base product dispatch.
        "PRIME_GEMM_SCRATCH",      // Reusable base-prime GEMM and matvec buffers.
        "KEPT_PANELS",             // Buffers of the last ordinary panel product.
        "RETAINED_WORKSPACE",      // Retained panel buffers and packed-power cache.
        "RETENTION_DISABLED",      // Scoped input for a zero workspace retention limit.
        "SCRATCH",                 // Reusable wide Karatsuba workspace.
        "UNLENT_PRIME_GEMM_CALLS", // Monotone tally of prime products without a lent part.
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

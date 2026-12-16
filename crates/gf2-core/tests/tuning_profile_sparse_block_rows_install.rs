//! Block-CSR conversion is local to the matrix even with installed RREF tuning.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::sparse::{
    deterministic_sparse_bitvec_fixture, deterministic_sparse_fixture, SpBitMatrix,
};
use gf2_core::tuning::{self, CoreTuning};

#[test]
fn profiles_reject_a_global_block_size() {
    let error = support::prepared_core_json(r#"{"sparse":{"block_csr_default_rows":32}}"#)
        .expect_err("block size belongs to the conversion");
    assert!(error.contains("block_csr_default_rows"), "{error}");
}

#[test]
#[should_panic(expected = "block_rows must be non-zero")]
fn zero_rows_per_block_is_invalid_even_for_empty_input() {
    SpBitMatrix::zeros(0, 0).to_block_csr(0);
}

support::fresh_tuning_test!(partial_rref_profile_leaves_block_partition_local, {
    // A conversion by itself must leave process tuning open for installation.
    let identity = SpBitMatrix::identity(65);
    let before = identity.to_default_block_csr();
    let profile = support::prepared_core_json(r#"{"sparse":{"rref_pivot_lookahead":3}}"#).unwrap();
    assert_eq!(tuning::install(profile), Ok(()));
    assert_eq!(identity.to_default_block_csr(), before);
    let active = tuning::active();
    let sparse = active.sparse();
    assert_eq!(sparse.rref_pivot_lookahead(), 3);
    assert_eq!(
        sparse.rref_direct_max_degree(),
        CoreTuning::CONSERVATIVE.sparse().rref_direct_max_degree()
    );

    let word = u64::BITS as usize;
    for rows in [0, 1, word - 1, word, word + 1, 3 * word + 1] {
        for cols in [0, 1, 63, 64, 65] {
            let csr = deterministic_sparse_fixture(rows, cols, cols.min(3));
            let x = deterministic_sparse_bitvec_fixture(cols);
            let expected = csr.matvec(&x);
            let automatic = csr.to_default_block_csr();
            assert_eq!(automatic.block_rows(), word);
            assert_eq!(automatic, csr.to_block_csr(word));
            assert_eq!(automatic.matvec(&x), expected);
            for size in [1, 5, word - 1, word + 1, usize::MAX] {
                let explicit = csr.to_block_csr(size);
                assert_eq!(explicit.block_rows(), size);
                assert_eq!(explicit.matvec(&x), expected);
            }
        }
    }
});

//! Resolution of the backend selectors.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::{
    kernels::ops::{
        and_inplace, and_popcount, not_inplace, or_inplace, popcount, resolve_xor_inplace,
        xor_bytes_kernel, xor_inplace,
    },
    tuning::{self, CoreTuning, ResolutionCause, SectionResolution, TuningSection},
    BitMatrix,
};

support::fresh_tuning_test!(
    a_resolved_bit_op_freezes_process_tuning,
    {
        let mut dst = [0u64; 1];
        resolve_xor_inplace(dst.len())(&mut dst, &[1]);
        let error = tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE))
            .expect_err("the resolved bit op resolved process tuning");
        assert_eq!(
            error.first_resolution.cause,
            ResolutionCause::FirstAccess {
                section_id: CoreTuning::ID
            }
        );
        assert!(matches!(
            tuning::active().resolution,
            SectionResolution::FrozenBeforeInstall { .. }
        ));
    },
    the_direct_bit_ops_leave_process_tuning_unresolved,
    {
        xor_bytes_kernel()(&mut [0; 32], &[1; 32]);
        for words in [1, 4, 8, 16] {
            BitMatrix::ones(2, words * 64).row_xor(0, 1);
            let mut dst = vec![u64::MAX; words];
            let src = vec![u64::MAX; words];
            xor_inplace(&mut dst, &src);
            and_inplace(&mut dst, &src);
            or_inplace(&mut dst, &src);
            not_inplace(&mut dst);
            assert_eq!(popcount(&dst), 0, "{words}");
            assert_eq!(and_popcount(&dst, &src), 0, "{words}");
        }
        assert_eq!(
            tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)),
            Ok(())
        );
    }
);

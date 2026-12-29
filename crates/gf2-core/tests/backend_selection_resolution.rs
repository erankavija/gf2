//! Resolution of the backend selectors.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::{
    kernels::ops::{
        and_inplace, and_popcount, not_inplace, or_inplace, popcount, resolve_xor_inplace,
        xor_bytes_kernel, xor_inplace,
    },
    reference::{self, BitBackend, Routes},
    tuning::{self, CoreTuning},
    BitMatrix,
};

support::fresh_tuning_test!(
    a_resolved_bit_op_leaves_process_tuning_unresolved,
    {
        let mut dst = [0u64; 1];
        resolve_xor_inplace(dst.len())(&mut dst, &[1]);
        assert_eq!(dst, [1]);
        assert_eq!(
            tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)),
            Ok(())
        );
    },
    the_direct_and_forced_bit_ops_leave_process_tuning_unresolved,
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
            for backend in [BitBackend::Scalar, BitBackend::SimdFrom(0)] {
                let routes = Routes::AUTOMATIC.with_bit_backend(backend);
                reference::xor_inplace(routes, &mut dst, &src);
                reference::xor_sources(routes, &mut dst, &[&src]);
                assert_eq!(reference::popcount(routes, &dst), 0, "{words}");
                assert_eq!(reference::and_popcount(routes, &dst, &src), 0, "{words}");
            }
        }
        assert_eq!(
            tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)),
            Ok(())
        );
    }
);

//! Installed-profile witness for `soa_batch.parallel_chunk_len` through the public [`BatchExtField`]
//! dispatch entry points. `tuning::install` resolves once per process, so
//! this binary installs one profile carrying the chunk length. The parallel
//! and scalar arms return equal output for every valid chunk length, so the
//! binary reads the effective chunk and partition count from each parallel
//! call and confirms that scalar calls record neither.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::compute::field::{
    last_effective_soa_chunk, last_effective_soa_partition_count, reset_last_effective_soa_chunk,
    run_in_dedicated_parallel_pool, soa_parallel_route, SoaParallelRoute,
};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{BatchExtField, CubicExt, ExtConfig, QuadraticExt};
use gf2_core::tuning::{self, CoreTuning};
use std::num::NonZeroUsize;

struct CfgBeta3;
impl ExtConfig for CfgBeta3 {
    type BaseField = Fp<65537>;
    const NON_RESIDUE: Fp<65537> = Fp::<65537>::new(3);
}
type Fq2Big = QuadraticExt<CfgBeta3>;

// This cubic quotient exercises the specialized kernel (@/issue/46db0a10).
struct CfgCubicBeta3;
impl ExtConfig for CfgCubicBeta3 {
    type BaseField = Fp<65537>;
    const NON_RESIDUE: Fp<65537> = Fp::<65537>::new(3);
}
type Fq3Big = CubicExt<CfgCubicBeta3>;

const INSTALLED_CHUNK_LEN: usize = 7;
const TWO_FULL_INSTALLED_CHUNKS: usize = 2 * INSTALLED_CHUNK_LEN;

support::fresh_tuning_test!(
    installed_soa_batch_profile_moves_route_boundary_and_chunk_length_is_deterministic,
    {
        let conservative_chunk_len = CoreTuning::CONSERVATIVE.soa_batch().parallel_chunk_len();
        let profile = support::prepared_core_json(
            r#"
        {
            "soa_batch": {"parallel_chunk_len": 7}
          }"#,
        )
        .expect("test profile is valid");

        assert_ne!(
        INSTALLED_CHUNK_LEN, conservative_chunk_len,
        "the installed chunk length must differ from the conservative default to prove the read moved"
    );
        assert_eq!(tuning::install(profile), Ok(()));

        // The witness cannot silently run against the conservative table: the
        // resolved-read accessors must report the installed values.
        let active_tuning = tuning::active();
        let soa_batch = active_tuning.soa_batch();
        assert_eq!(soa_batch.parallel_chunk_len(), INSTALLED_CHUNK_LEN);

        // Route boundary: soa_parallel_route delegates to the same private
        // resolved reporter the dispatcher
        // (should_parallelize_soa_batch_resolved) consumes, so this asserts
        // production dispatch code, not a test-local comparison.
        assert_eq!(
            soa_parallel_route(TWO_FULL_INSTALLED_CHUNKS - 1),
            SoaParallelRoute::Sequential
        );
        assert_eq!(soa_parallel_route(0), SoaParallelRoute::Sequential);
        assert_eq!(
            soa_parallel_route(TWO_FULL_INSTALLED_CHUNKS),
            SoaParallelRoute::Parallel
        );
        assert_eq!(
            soa_parallel_route(TWO_FULL_INSTALLED_CHUNKS + 1),
            SoaParallelRoute::Parallel
        );

        // The scalar arm (below two full chunks) records nothing: proves the
        // hook only fires on the parallel path, so a `Some` result below can't
        // be a stale value from an earlier call.
        reset_last_effective_soa_chunk();
        assert_eq!(last_effective_soa_chunk(), None);
        let scalar_len = TWO_FULL_INSTALLED_CHUNKS - 1;
        let scalar_a: Vec<Fq2Big> = (0..scalar_len)
            .map(|i| {
                Fq2Big::new(
                    Fp::new((17 * i as u64 + 3) % 65537),
                    Fp::new((29 * i as u64 + 5) % 65537),
                )
            })
            .collect();
        let scalar_ba = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&scalar_a);
        let _ = scalar_ba.batch_square_quadratic::<CfgBeta3>();
        assert_eq!(
        last_effective_soa_chunk(),
        None,
        "a scalar-arm call (len {scalar_len} < {TWO_FULL_INSTALLED_CHUNKS}) must not record a chunk"
    );

        // Lengths at or above two installed chunks, including
        // ones the installed chunk length does not divide, match direct
        // scalar arithmetic. Each call is bracketed by a reset and a
        // `last_effective_soa_chunk` check, so the observation is that
        // call's own. The loop runs inside a dedicated two-thread pool, which
        // satisfies the dispatcher's thread gate
        // (`rayon::current_num_threads() > 1`).
        run_in_dedicated_parallel_pool(NonZeroUsize::new(2), || {
            for &len in &[
                TWO_FULL_INSTALLED_CHUNKS,
                TWO_FULL_INSTALLED_CHUNKS + 3,
                6 * INSTALLED_CHUNK_LEN, // an exact multiple of the installed chunk length
                3 * INSTALLED_CHUNK_LEN + TWO_FULL_INSTALLED_CHUNKS,
            ] {
                let a2: Vec<Fq2Big> = (0..len)
                    .map(|i| {
                        Fq2Big::new(
                            Fp::new((17 * i as u64 + 3) % 65537),
                            Fp::new((29 * i as u64 + 5) % 65537),
                        )
                    })
                    .collect();
                let b2: Vec<Fq2Big> = (0..len)
                    .map(|i| {
                        Fq2Big::new(
                            Fp::new((31 * i as u64 + 7) % 65537),
                            Fp::new((43 * i as u64 + 11) % 65537),
                        )
                    })
                    .collect();
                let ba2 = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&a2);
                let bb2 = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&b2);
                let expected_mul2: Vec<Fq2Big> =
                    a2.iter().zip(b2.iter()).map(|(x, y)| *x * *y).collect();
                let expected_square2: Vec<Fq2Big> = a2.iter().map(|x| *x * *x).collect();

                reset_last_effective_soa_chunk();
                let got_mul2 = ba2
                    .batch_mul_quadratic::<CfgBeta3>(&bb2)
                    .to_quadratic::<CfgBeta3>();
                assert_eq!(
                last_effective_soa_chunk(),
                Some(INSTALLED_CHUNK_LEN),
                "quadratic mul len {len} must run its parallel arm and consume the installed chunk length"
            );
                assert_eq!(
                    last_effective_soa_partition_count(),
                    Some(len.div_ceil(INSTALLED_CHUNK_LEN))
                );
                assert_eq!(
                    got_mul2, expected_mul2,
                    "installed chunk_len={INSTALLED_CHUNK_LEN} quadratic mul len {len}"
                );

                reset_last_effective_soa_chunk();
                let got_square2 = ba2
                    .batch_square_quadratic::<CfgBeta3>()
                    .to_quadratic::<CfgBeta3>();
                assert_eq!(
                last_effective_soa_chunk(),
                Some(INSTALLED_CHUNK_LEN),
                "quadratic square len {len} must run its parallel arm and consume the installed chunk length"
            );
                assert_eq!(
                    last_effective_soa_partition_count(),
                    Some(len.div_ceil(INSTALLED_CHUNK_LEN))
                );
                assert_eq!(
                    got_square2, expected_square2,
                    "installed chunk_len={INSTALLED_CHUNK_LEN} quadratic square len {len}"
                );

                let a3: Vec<Fq3Big> = (0..len)
                    .map(|i| {
                        Fq3Big::new(
                            Fp::new((17 * i as u64 + 3) % 65537),
                            Fp::new((29 * i as u64 + 5) % 65537),
                            Fp::new((37 * i as u64 + 13) % 65537),
                        )
                    })
                    .collect();
                let b3: Vec<Fq3Big> = (0..len)
                    .map(|i| {
                        Fq3Big::new(
                            Fp::new((31 * i as u64 + 7) % 65537),
                            Fp::new((43 * i as u64 + 11) % 65537),
                            Fp::new((47 * i as u64 + 19) % 65537),
                        )
                    })
                    .collect();
                let ba3 = BatchExtField::<Fp<65537>, 3>::from_cubic::<CfgCubicBeta3>(&a3);
                let bb3 = BatchExtField::<Fp<65537>, 3>::from_cubic::<CfgCubicBeta3>(&b3);
                let expected_mul3: Vec<Fq3Big> =
                    a3.iter().zip(b3.iter()).map(|(x, y)| *x * *y).collect();
                let expected_square3: Vec<Fq3Big> = a3.iter().map(|x| *x * *x).collect();

                reset_last_effective_soa_chunk();
                let got_mul3 = ba3
                    .batch_mul_cubic::<CfgCubicBeta3>(&bb3)
                    .to_cubic::<CfgCubicBeta3>();
                assert_eq!(
                last_effective_soa_chunk(),
                Some(INSTALLED_CHUNK_LEN),
                "cubic mul len {len} must run its parallel arm and consume the installed chunk length"
            );
                assert_eq!(
                    last_effective_soa_partition_count(),
                    Some(len.div_ceil(INSTALLED_CHUNK_LEN))
                );
                assert_eq!(
                    got_mul3, expected_mul3,
                    "installed chunk_len={INSTALLED_CHUNK_LEN} cubic mul len {len}"
                );

                reset_last_effective_soa_chunk();
                let got_square3 = ba3
                    .batch_square_cubic::<CfgCubicBeta3>()
                    .to_cubic::<CfgCubicBeta3>();
                assert_eq!(
                last_effective_soa_chunk(),
                Some(INSTALLED_CHUNK_LEN),
                "cubic square len {len} must run its parallel arm and consume the installed chunk length"
            );
                assert_eq!(
                    last_effective_soa_partition_count(),
                    Some(len.div_ceil(INSTALLED_CHUNK_LEN))
                );
                assert_eq!(
                    got_square3, expected_square3,
                    "installed chunk_len={INSTALLED_CHUNK_LEN} cubic square len {len}"
                );
            }
        });
    },
    soa_batch_admission_requires_two_full_installed_chunks,
    {
        let profile = support::prepared_core_json(r#"{"soa_batch":{"parallel_chunk_len":7}}"#)
            .expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));

        for len in [0, 1, 6, 7, 13] {
            assert_eq!(
                soa_parallel_route(len),
                SoaParallelRoute::Sequential,
                "len={len} has fewer than two full seven-element chunks"
            );
        }
        for len in [14, 15, usize::MAX] {
            assert_eq!(
                soa_parallel_route(len),
                SoaParallelRoute::Parallel,
                "len={len} has at least two full seven-element chunks"
            );
        }

        let short_q: Vec<Fq2Big> = (0..14)
            .map(|i| Fq2Big::new(Fp::new(i as u64), Fp::new((i + 1) as u64)))
            .collect();
        let short_c: Vec<Fq3Big> = (0..14)
            .map(|i| {
                Fq3Big::new(
                    Fp::new(i as u64),
                    Fp::new((i + 1) as u64),
                    Fp::new((i + 2) as u64),
                )
            })
            .collect();
        let short_q_batch = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&short_q);
        let short_c_batch = BatchExtField::<Fp<65537>, 3>::from_cubic::<CfgCubicBeta3>(&short_c);
        run_in_dedicated_parallel_pool(NonZeroUsize::new(1), || {
            assert_eq!(soa_parallel_route(14), SoaParallelRoute::Parallel);
            reset_last_effective_soa_chunk();
            let _ = short_q_batch.batch_mul_quadratic::<CfgBeta3>(&short_q_batch);
            assert_eq!(last_effective_soa_chunk(), None);
            assert_eq!(last_effective_soa_partition_count(), None);
            reset_last_effective_soa_chunk();
            let _ = short_q_batch.batch_square_quadratic::<CfgBeta3>();
            assert_eq!(last_effective_soa_chunk(), None);
            assert_eq!(last_effective_soa_partition_count(), None);
            reset_last_effective_soa_chunk();
            let _ = short_c_batch.batch_mul_cubic::<CfgCubicBeta3>(&short_c_batch);
            assert_eq!(last_effective_soa_chunk(), None);
            assert_eq!(last_effective_soa_partition_count(), None);
            reset_last_effective_soa_chunk();
            let _ = short_c_batch.batch_square_cubic::<CfgCubicBeta3>();
            assert_eq!(last_effective_soa_chunk(), None);
            assert_eq!(last_effective_soa_partition_count(), None);
        });

        let empty_q = BatchExtField::<Fp<65537>, 2>::new([Vec::new(), Vec::new()]);
        let empty_c = BatchExtField::<Fp<65537>, 3>::new([Vec::new(), Vec::new(), Vec::new()]);
        let one_chunk_q = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&short_q[..13]);
        let one_chunk_c =
            BatchExtField::<Fp<65537>, 3>::from_cubic::<CfgCubicBeta3>(&short_c[..13]);
        run_in_dedicated_parallel_pool(NonZeroUsize::new(2), || {
            for q in [&empty_q, &one_chunk_q] {
                reset_last_effective_soa_chunk();
                let _ = q.batch_mul_quadratic::<CfgBeta3>(q);
                assert_eq!(last_effective_soa_chunk(), None);
                assert_eq!(last_effective_soa_partition_count(), None);
                reset_last_effective_soa_chunk();
                let _ = q.batch_square_quadratic::<CfgBeta3>();
                assert_eq!(last_effective_soa_chunk(), None);
                assert_eq!(last_effective_soa_partition_count(), None);
            }
            for c in [&empty_c, &one_chunk_c] {
                reset_last_effective_soa_chunk();
                let _ = c.batch_mul_cubic::<CfgCubicBeta3>(c);
                assert_eq!(last_effective_soa_chunk(), None);
                assert_eq!(last_effective_soa_partition_count(), None);
                reset_last_effective_soa_chunk();
                let _ = c.batch_square_cubic::<CfgCubicBeta3>();
                assert_eq!(last_effective_soa_chunk(), None);
                assert_eq!(last_effective_soa_partition_count(), None);
            }
        });

        run_in_dedicated_parallel_pool(NonZeroUsize::new(2), || {
            let a: Vec<Fq2Big> = (0..15)
                .map(|i| Fq2Big::new(Fp::new(i as u64), Fp::new((i + 1) as u64)))
                .collect();
            let b: Vec<Fq2Big> = (0..15)
                .map(|i| Fq2Big::new(Fp::new((i + 2) as u64), Fp::new((i + 3) as u64)))
                .collect();
            let batch_a = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&a);
            let batch_b = BatchExtField::<Fp<65537>, 2>::from_quadratic::<CfgBeta3>(&b);
            let expected: Vec<_> = a.iter().zip(&b).map(|(x, y)| *x * *y).collect();

            reset_last_effective_soa_chunk();
            let got = batch_a
                .batch_mul_quadratic::<CfgBeta3>(&batch_b)
                .to_quadratic::<CfgBeta3>();
            assert_eq!(got, expected);
            assert_eq!(last_effective_soa_chunk(), Some(7));
            assert_eq!(last_effective_soa_partition_count(), Some(3));
        });
    },
    omitted_soa_batch_profile_uses_structural_default,
    {
        let chunk_len = CoreTuning::CONSERVATIVE.soa_batch().parallel_chunk_len();
        let threshold = 2 * chunk_len;
        assert_eq!(soa_parallel_route(0), SoaParallelRoute::Sequential);
        assert_eq!(
            soa_parallel_route(threshold - 1),
            SoaParallelRoute::Sequential
        );
        assert_eq!(soa_parallel_route(threshold), SoaParallelRoute::Parallel);
        assert_eq!(soa_parallel_route(usize::MAX), SoaParallelRoute::Parallel);
    },
    unrelated_partial_profile_keeps_soa_structural_default,
    {
        let profile =
            support::prepared_core_json(r#"{"bit_matrix":{"transpose_macro_tile_blocks":3}}"#)
                .expect("unrelated partial profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));
        let threshold = 2 * CoreTuning::CONSERVATIVE.soa_batch().parallel_chunk_len();
        assert_eq!(
            soa_parallel_route(threshold - 1),
            SoaParallelRoute::Sequential
        );
        assert_eq!(soa_parallel_route(threshold), SoaParallelRoute::Parallel);
    }
);

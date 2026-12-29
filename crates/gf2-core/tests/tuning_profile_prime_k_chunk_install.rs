//! Prime-field cascade depths under an installed `prime_route.f64_k_chunk_cap`
//! and a forced f32 depth: each consumer executes the depth the bound, its
//! inner dimension and its own limits leave, products and Schur updates stay
//! those of the schoolbook sum, and the reported arm stays that of the
//! conservative table.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::bench_seed::fp_matrix_from_seed;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreTuning};

/// Asserts `gemm` against the schoolbook sum over canonical residues.
fn assert_schoolbook_product<const P: u64>(m: usize, k: usize, n: usize) {
    let a = fp_matrix_from_seed::<P>(m, k, 0x5eed_0817);
    let b = fp_matrix_from_seed::<P>(k, n, 0x5eed_fc47);
    let product = gemm(&a, &b);
    for i in 0..m {
        for j in 0..n {
            let sum = (0..k).fold(0u64, |sum, t| {
                (sum + a.get(i, t).value() * b.get(t, j).value()) % P
            });
            assert_eq!(product.get(i, j).value(), sum, "P={P} cell ({i}, {j})");
        }
    }
}

/// Runs one fused Schur update `c -= a·b` and returns the largest depths it
/// executed and packed, or `None` when the SIMD route declined it and left
/// `c` unchanged.
#[cfg(feature = "simd")]
fn schur_depths<const P: u64>(m: usize, k: usize, n: usize) -> Option<(usize, usize)> {
    use gf2_core::field::matrix::observe_gemm;
    use gf2_core::field::FiniteField;

    let a = fp_matrix_from_seed::<P>(m, k, 0x5c40_0001);
    let b = fp_matrix_from_seed::<P>(k, n, 0x5c40_0002);
    let c = fp_matrix_from_seed::<P>(m, n, 0x5c40_0003);
    let product = gemm(&a, &b);
    let mut out = c.clone();
    let (used, observed) = observe_gemm(|| {
        Fp::<P>::try_simd_schur_update(
            gf2_core::reference::Routes::AUTOMATIC,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        )
    });
    let mut expected = c;
    if used {
        for i in 0..m {
            for j in 0..n {
                expected.set(i, j, expected.get(i, j) - product.get(i, j));
            }
        }
    }
    assert_eq!(out, expected, "P={P} shape {m}×{k}×{n}");
    let depths = observed.prime_depth().zip(observed.prime_packed_depth());
    assert_eq!(depths.is_some(), used, "P={P} shape {m}×{k}×{n}");
    depths
}

#[test]
fn chunk_caps_outside_their_range_are_rejected() {
    let above = gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP_MAX + 1;
    for value in [0, above] {
        let body = format!(r#"{{"prime_route": {{"f64_k_chunk_cap": {value}}}}}"#);
        let error = support::prepared_core_json(&body).expect_err("the cap is out of range");
        assert!(error.contains("prime_route.f64_k_chunk_cap"), "{error}");
    }
}

fn install(body: &str) {
    let profile = support::prepared_core_json(body).expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
}

/// The medium output width from which ordinary GEMM takes the f64 cascade.
const F64_WIDTH: usize = 512;

support::fresh_tuning_test!(
    schur_charges_each_panel_reduction,
    {
        #[cfg(feature = "simd")]
        {
            install(r#"{"prime_route":{"f64_k_chunk_cap":1}}"#);
            assert_eq!(schur_depths::<65521>(3, 32, F64_WIDTH), None);
        }
    },
    installed_f64_cap_bounds_products_and_schur_updates,
    {
        let f64_cap = 5;
        assert!(f64_cap < CoreTuning::CONSERVATIVE.prime_route().f64_k_chunk_cap());
        install(&format!(
            r#"{{"prime_route": {{"f64_k_chunk_cap": {f64_cap}}}}}"#
        ));
        assert_eq!(tuning::active().prime_route().f64_k_chunk_cap(), f64_cap);

        // Inner dimensions on both sides of the installed cap and off its
        // multiples, at the narrowest output width the cascade takes.
        for k in [1, f64_cap - 1, f64_cap, f64_cap + 1, 4 * f64_cap + 3] {
            assert_schoolbook_product::<65521>(5, k, F64_WIDTH);
            assert_schoolbook_product::<251>(5, k, F64_WIDTH);
        }

        #[cfg(feature = "simd")]
        {
            use gf2_core::field::matrix::observe_gemm;
            use gf2_core::gfp::simd_ops::{prime_gemm_k_chunk_cap, PrimeGemmRoute};
            use gf2_core::reference::{self, Routes};

            let cascade = gf2_kernels_simd::fp_medium_f64::detect().is_some();
            let medium =
                reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, 5, 64, F64_WIDTH);
            assert_eq!(cascade, medium == PrimeGemmRoute::F64Cascade);
            assert_eq!(
                prime_gemm_k_chunk_cap(PrimeGemmRoute::F64Cascade),
                Some(f64_cap)
            );
            assert_eq!(prime_gemm_k_chunk_cap(PrimeGemmRoute::U16Panel), None);

            // The kernel takes the installed cap, then the inner dimension.
            for (k, executed) in [(64, f64_cap), (f64_cap - 2, f64_cap - 2)] {
                let a = fp_matrix_from_seed::<65521>(5, k, 1);
                let b = fp_matrix_from_seed::<65521>(k, F64_WIDTH, 2);
                let (_, observed) = observe_gemm(|| gemm(&a, &b));
                assert_eq!(observed.prime_depth(), cascade.then_some(executed), "k={k}");
            }
            let a = fp_matrix_from_seed::<65521>(5, 64, 1);
            let b = fp_matrix_from_seed::<65521>(64, F64_WIDTH - 1, 2);
            let (_, observed) = observe_gemm(|| gemm(&a, &b));
            assert_eq!(observed.prime_depth(), None, "the u16 panel takes no cap");

            let schur = cascade && gf2_kernels_simd::fp_small_f32::detect().is_some();
            for (k, depth) in [(64, f64_cap), (f64_cap - 2, f64_cap - 2)] {
                assert_eq!(
                    schur_depths::<65521>(8, k, F64_WIDTH),
                    schur.then_some((depth, depth)),
                    "k={k}"
                );
            }
            // The byte-prime Schur update keeps the fixed f32 depth, above k.
            assert_eq!(schur_depths::<251>(8, 64, 128), schur.then_some((64, 64)));
        }
    },
    forced_f32_depth_bounds_byte_prime_schur_updates,
    {
        #[cfg(feature = "simd")]
        {
            use gf2_core::gfp::simd_ops::force_f32_depth;
            use gf2_kernels_simd::fp_small_f32::{max_schur_depth, K_CHUNK_CAP};

            let available = gf2_kernels_simd::fp_small_f32::detect().is_some();
            // One pass holds the most products whose sum stays exact in f32.
            let exact = max_schur_depth(251);
            // The fixed depth: k binds, then the exactness bound inside a
            // panel packed to the depth.
            let fixed = || {
                for (k, executed, packed) in [(64, 64, 64), (K_CHUNK_CAP + 6, exact, K_CHUNK_CAP)] {
                    assert_eq!(
                        schur_depths::<251>(8, k, 128),
                        available.then_some((executed, packed)),
                        "k={k}"
                    );
                }
            };
            fixed();
            for (forced, (m, k, n), executed, packed) in [
                // The forced depth binds.
                (1, (8, 64, 128), 1, 1),
                (7, (8, 64, 128), 7, 7),
                (7, (9, 22, 25), 7, 7),
                (7, (4, 14, 512), 7, 7),
                (exact, (8, exact + 1, 128), exact, exact),
                // The inner dimension binds.
                (100, (8, 64, 128), 64, 64),
                (exact + 1, (8, exact - 1, 128), exact - 1, exact - 1),
                // The exactness bound splits a panel packed to the forced
                // depth, then one packed to the inner dimension.
                (exact + 1, (8, 2 * exact + 2, 128), exact, exact + 1),
                (3 * exact, (8, 2 * exact, 128), exact, 2 * exact),
            ] {
                force_f32_depth(std::num::NonZeroUsize::new(forced));
                assert_eq!(
                    schur_depths::<251>(m, k, n),
                    available.then_some((executed, packed)),
                    "forced {forced}, {m}×{k}×{n}"
                );
            }
            force_f32_depth(std::num::NonZeroUsize::new(7));
            for (k, depth) in [(64, 7), (5, 5)] {
                assert_eq!(
                    schur_depths::<241>(8, k, 128),
                    available.then_some((depth, depth)),
                    "k={k}"
                );
            }
            force_f32_depth(None);
            fixed();
        }
    },
    installed_f64_cap_bounds_block_krylov_products,
    {
        check_block_krylov(2, 5, Some(5));
    },
    inner_dimension_bounds_block_krylov_products,
    {
        check_block_krylov(2, KRYLOV_ORDER + 1, Some(KRYLOV_ORDER));
    },
    one_column_krylov_reads_no_cap,
    {
        check_block_krylov(1, 5, None);
    },
    installed_f64_cap_bounds_resident_elimination,
    {
        let f64_cap = 5;
        install(&format!(
            r#"{{"prime_route": {{"f64_k_chunk_cap": {f64_cap}}}}}"#
        ));
        let order = CoreTuning::CONSERVATIVE.prime_route().resident_min_order();
        let a = fp_matrix_from_seed::<1_000_003>(order, order, 7);
        check_resident_depth(&a, Some(f64_cap));
    },
    source_rows_and_cache_bound_resident_elimination,
    {
        // The first split factors half the columns, so the widest update has
        // half the order in source rows. One chunk keeps a register tile's
        // operands in the first-level cache.
        let (mr, nr) = gf2_kernels_simd::fp_medium_f64::ExactTile::FourByTwelve.shape();
        let chunk = (tuning::host_caches().l1d / (size_of::<f64>() * (mr + nr))).max(1);
        let cap = 2 * chunk;
        install(&format!(
            r#"{{"prime_route": {{"f64_k_chunk_cap": {cap}, "resident_min_order": 1}}}}"#
        ));
        for strips in [8, 2 * (chunk / nr + 1)] {
            let order = strips * nr;
            let a = fp_matrix_from_seed::<1_000_003>(order, order, 7);
            check_resident_depth(&a, Some(chunk.min(order / 2)));
        }
    },
    resident_order_admits_from_its_installed_bound,
    {
        let order = 96;
        install(&format!(
            r#"{{"prime_route": {{"f64_k_chunk_cap": 5, "resident_min_order": {order}}}}}"#
        ));
        assert_eq!(tuning::active().prime_route().resident_min_order(), order);
        for (rows, cols, expected) in [
            (order, order, Some(5)),
            (order - 1, order + 7, None),
            (order + 7, order - 1, None),
            (order, order + 7, Some(5)),
        ] {
            let a = fp_matrix_from_seed::<1_000_003>(rows, cols, 9);
            check_resident_depth(&a, expected);
        }
    },
    resident_order_maximum_selects_word_elimination,
    {
        install(r#"{"prime_route": {"resident_min_order": 18446744073709551615}}"#);
        let order = CoreTuning::CONSERVATIVE.prime_route().resident_min_order();
        let a = fp_matrix_from_seed::<1_000_003>(order, order, 7);
        check_resident_depth(&a, None);
    }
);

/// Inner dimension of the block Krylov products under test.
const KRYLOV_ORDER: usize = 65;

/// Computes a medium-prime characteristic polynomial through the block
/// Krylov route of `width` columns under `f64_cap` and compares the largest
/// executed depth with `expected`, or with `None` without an f64 kernel.
fn check_block_krylov(width: usize, f64_cap: usize, expected: Option<usize>) {
    install(&format!(
        r#"{{"prime_route": {{"f64_k_chunk_cap": {f64_cap}}}}}"#
    ));
    let a = fp_matrix_from_seed::<65521>(KRYLOV_ORDER, KRYLOV_ORDER, 11);
    let charpoly = a.charpoly_cubic();
    use gf2_core::reference::{Extent, Routes};
    let routes = Routes::AUTOMATIC.with_krylov_width(Extent::Exactly(width.try_into().unwrap()));
    #[cfg(feature = "simd")]
    {
        let (block, observed) = gf2_core::field::matrix::observe_gemm(|| routes.on(&a).charpoly());
        assert_eq!(block, charpoly);
        let packed = gf2_kernels_simd::fp_medium_f64::detect().is_some();
        assert_eq!(observed.prime_depth(), expected.filter(|_| packed));
    }
    #[cfg(not(feature = "simd"))]
    {
        let _ = expected;
        assert_eq!(routes.on(&a).charpoly(), charpoly);
    }
}

/// Factors `a` and compares the largest resident update chunk with
/// `expected`, or with `None` when the host has no exact f64 tile.
fn check_resident_depth<const P: u64>(a: &FieldMatrix<Fp<P>>, expected: Option<usize>) {
    #[cfg(not(feature = "simd"))]
    let _ = expected;
    let rank = a.rank();
    #[cfg(feature = "simd")]
    {
        let (observed_rank, observed) = gf2_core::field::matrix::observe_gemm(|| a.rank());
        assert_eq!(observed_rank, rank);
        let resident = gf2_kernels_simd::fp_medium_f64::detect().is_some();
        let expected = expected.filter(|_| resident);
        assert_eq!(observed.prime_depth(), expected, "P={P} {:?}", a.shape());
        assert_eq!(observed.prime_packed_depth(), expected);
    }
    assert_eq!(rank, a.rows().min(a.cols()));
}

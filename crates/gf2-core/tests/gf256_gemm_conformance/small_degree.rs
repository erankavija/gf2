use std::num::NonZeroUsize;

use gf2_core::field::axiom_tests::test_const_field_axioms;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    take_last_gf256_gemm_route, take_small_degree_gemm_route, Gf2mByte, Gf2mWide, Gf2mWideConfig,
    Poly11b, Poly11d, ScalarDispatch, SmallDegreeGemmRoute,
};
use gf2_core::tuning::{self, SkinnyOutputGemm, SkinnyOutputRoute};
use proptest::prelude::*;

use super::{
    binary_schoolbook_gemm, conformance_shapes, reaches_the_hook, seeded_bytes, support, wide_gemm,
};

pub(super) struct Config<const DEGREE: usize, const MODULUS: u16>;

impl<const DEGREE: usize, const MODULUS: u16> Gf2mWideConfig<1> for Config<DEGREE, MODULUS> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [(MODULUS ^ (1 << DEGREE)) as u64];
}

pub(super) type Shape = (usize, usize, usize);

macro_rules! for_each_config {
    ($check:ident $(, $arg:expr)?) => {
        $check::<Config<2, 0x07>>($($arg)?);
        $check::<Config<3, 0x0b>>($($arg)?);
        $check::<Config<3, 0x0d>>($($arg)?);
        $check::<Config<4, 0x13>>($($arg)?);
        $check::<Config<4, 0x19>>($($arg)?);
        $check::<Config<5, 0x25>>($($arg)?);
        $check::<Config<5, 0x29>>($($arg)?);
        $check::<Config<6, 0x43>>($($arg)?);
        $check::<Config<6, 0x61>>($($arg)?);
        $check::<Config<7, 0x83>>($($arg)?);
        $check::<Config<7, 0x89>>($($arg)?);
    };
}

#[test]
fn one_word_small_degree_field_laws() {
    fn check<Cfg: Gf2mWideConfig<1>>() {
        let residues = (0..1u64 << Cfg::M)
            .prop_map(Gf2mWide::<1, Cfg>::from_u64)
            .boxed();
        test_const_field_axioms(residues, 2);
    }
    for_each_config!(check);
}

#[test]
fn byte_carriers_pass_the_shared_field_laws() {
    fn check<Cfg: Gf2mWideConfig<1>>() {
        let mask = ((1u16 << Cfg::M) - 1) as u8;
        assert_eq!(size_of::<Gf2mByte<Cfg>>(), 1);
        test_const_field_axioms((0..=mask).prop_map(Gf2mByte::<Cfg>::new).boxed(), 2);
    }
    for_each_config!(check);
    check::<gf2_core::gf2m::Poly11d>();
}

#[test]
fn quartic_byte_products_match_schoolbook() {
    type F = Gf2mByte<Config<4, 0x13>>;
    for n in [0, 1, 15, 16, 17, 63, 64, 65] {
        let input = |seed| {
            let bytes: Vec<_> = seeded_bytes(seed, n * n)
                .into_iter()
                .map(|b| b & 15)
                .collect();
            let matrix = FieldMatrix::from_row_major(n, n, F::from_byte_vec(bytes.clone()).into());
            (bytes, matrix)
        };
        let (left, a) = input(0x13);
        let (right, b) = input(0x31);
        let product = gemm(&a, &b).into_row_major();
        assert_eq!(
            F::as_byte_slice(product.as_slice()),
            binary_schoolbook_gemm(&left, &right, (n, n, n), 4, 0x13)
        );
    }
}

pub(super) fn check_products(observe: impl Fn(usize, Shape) + Copy) {
    for_each_config!(check_field_products, observe);
}

fn check_field_products<Cfg: Gf2mWideConfig<1>>(observe: impl Fn(usize, Shape)) {
    let order = 1 << Cfg::M;
    let mask = (order - 1) as u8;
    let min_rows = order + Cfg::M;
    let full_modulus = (order | Cfg::MODULUS[0] as usize) as u16;
    let seed = u64::from(full_modulus);
    let check = |shape, a: &[u8], b: &[u8]| {
        check_product::<Cfg>(shape, a, b, || observe(Cfg::M, shape));
    };

    let mut shapes = conformance_shapes();
    for size in [0, 1, 8, 31, 32, 33, 63, 64, 65] {
        shapes.extend([(size, 3, 9), (3, size, 9), (min_rows, 5, size)]);
    }
    shapes.extend([(min_rows - 1, 7, 8), (137, 129, 8), (min_rows, 67, 32)]);
    for shape @ (m, k, n) in shapes {
        let mut a = seeded_bytes(0x9eed_0012 ^ seed, m * k);
        let mut b = seeded_bytes(0x9eed_0013 ^ seed, k * n);
        for value in a.iter_mut().chain(&mut b) {
            *value &= mask;
        }
        check(shape, &a, &b);
    }

    let values: Vec<_> = (0..=mask).collect();
    if Cfg::M == 4 {
        let a: Vec<_> = values.iter().copied().cycle().take(min_rows).collect();
        check((min_rows, 1, order), &a, &values);
    }

    let size = Cfg::M;
    let basis: Vec<_> = (0..size * size)
        .map(|i| 1 << ((i / size + i % size) % size))
        .collect();
    let mut identity = vec![0; size * size];
    for i in 0..size {
        identity[i * size + i] = 1;
    }
    let square = (size, size, size);
    check(square, &basis, &identity);
    check(square, &identity, &basis);
    check(square, &basis, &vec![0; size * size]);
    check((1, 2, size), &[mask, mask], &basis[..size].repeat(2));
}

pub(super) fn check_product<Cfg: Gf2mWideConfig<1>>(
    shape: Shape,
    left: &[u8],
    right: &[u8],
    observe: impl Fn(),
) {
    let (m, k, n) = shape;
    let modulus = (1 << Cfg::M) | Cfg::MODULUS[0] as u16;
    let expected = binary_schoolbook_gemm(left, right, shape, Cfg::M, modulus);
    assert_eq!(wide_gemm::<Cfg>(shape, left, right), expected);
    observe();

    let matrix = |rows, cols, bytes: &[u8]| {
        FieldMatrix::from_row_major(
            rows,
            cols,
            Gf2mByte::<Cfg>::from_byte_vec(bytes.to_vec()).into(),
        )
    };
    let product = gemm(&matrix(m, k, left), &matrix(k, n, right));
    assert_eq!((product.rows(), product.cols()), (m, n));
    assert_eq!(
        Gf2mByte::as_byte_slice(product.into_row_major().as_slice()),
        expected
    );
    observe();
}

// The wide product can compute independent column panels of a dense square.
// This keeps the large oracle on its admitted single-coefficient route.
fn square_product<Cfg: Gf2mWideConfig<1>>(n: usize) -> Option<SmallDegreeGemmRoute> {
    let mask = ((1 << Cfg::M) - 1) as u8;
    let input = |seed| {
        let bytes: Vec<_> = seeded_bytes(seed, n * n)
            .into_iter()
            .map(|x| x & mask)
            .collect();
        let wide = super::wide_matrix::<Cfg>(n, n, &bytes);
        let byte = FieldMatrix::from_row_major(n, n, Gf2mByte::<Cfg>::from_byte_vec(bytes).into());
        (byte, wide)
    };
    let (a, wide_a) = input(0x5eed_0032);
    let (b, wide_b) = input(0x5eed_0034);
    take_small_degree_gemm_route();
    let result = gemm(&a, &b);
    let route = take_small_degree_gemm_route();
    assert_eq!((result.rows(), result.cols()), (n, n));
    for first in (0..n).step_by(64) {
        let end = n.min(first + 64);
        let expected = gemm(&wide_a, &wide_b.submat(.., first..end).to_owned());
        for i in 0..n {
            for (byte, wide) in result.row(i)[first..end].iter().zip(expected.row(i)) {
                assert_eq!(u64::from(byte.value()), wide.words()[0]);
            }
        }
    }
    route
}

fn check_square_boundaries() {
    for n in [0, 1, 15, 16, 17, 63, 64, 65, 256] {
        square_product::<Config<2, 0x07>>(n);
        square_product::<Config<3, 0x0d>>(n);
        square_product::<Config<4, 0x19>>(n);
    }
}

#[test]
fn automatic_square_products_match_wide() {
    check_square_boundaries();
}

#[test]
fn order_64_squares_keep_the_shared_single_table() {
    // The square planner runs only after the shared plan declines.
    assert_eq!(
        square_product::<Config<2, 0x07>>(64),
        Some(SmallDegreeGemmRoute::NewtonJohn)
    );
    assert_eq!(
        square_product::<Config<4, 0x13>>(64),
        Some(SmallDegreeGemmRoute::NewtonJohn)
    );
}

#[test]
fn quadratic_squares_use_single_tables_through_the_cache_boundary() {
    let caches = tuning::host_caches();
    let slots = 32;
    let word_limit = (caches.l1d / 2 / (4 * 8))
        .isqrt()
        .next_power_of_two()
        .max(caches.line / 8);
    for n in [257usize, 512, 513]
        .into_iter()
        .filter(|n| n * n <= caches.l2 / 2)
    {
        let words = n.div_ceil(slots);
        let route = if words * 4 * 8 <= caches.l1d / 2 && words <= word_limit {
            SmallDegreeGemmRoute::NewtonJohn
        } else {
            SmallDegreeGemmRoute::Baseline
        };
        assert_eq!(square_product::<Config<2, 0x07>>(n), Some(route), "{n}");
    }
}

#[test]
fn cache_resident_cubic_square_uses_single_table() {
    let caches = tuning::host_caches();
    if caches.l2 / 2 >= 256 * 256 && caches.l1d >= 32 * 1024 {
        assert_eq!(
            square_product::<Config<3, 0x0b>>(256),
            Some(SmallDegreeGemmRoute::NewtonJohn)
        );
    }
}

#[test]
fn cache_resident_quartic_square_uses_single_table() {
    let caches = tuning::host_caches();
    if caches.l2 / 2 >= 256 * 256 && caches.l1d >= 32 * 1024 {
        assert_eq!(
            square_product::<Config<4, 0x13>>(256),
            Some(SmallDegreeGemmRoute::NewtonJohn)
        );
    }
}

#[test]
fn large_quartic_square_uses_pairs() {
    let caches = tuning::host_caches();
    if caches.l2 / 2 < 1024 * 1024 && caches.l2 / 4 >= 256 * caches.line && caches.line <= 128 {
        for n in [1024, 1025] {
            assert_eq!(
                square_product::<Config<4, 0x19>>(n),
                Some(SmallDegreeGemmRoute::Grouped { coefficients: 2 })
            );
        }
    }
}

#[test]
fn large_quadratic_square_groups_four_coefficients() {
    let caches = tuning::host_caches();
    for n in [513, 1024] {
        if caches.l2 / 2 < n * n && caches.l2 / 4 >= 256 * caches.line && caches.line <= 128 {
            assert_eq!(
                square_product::<Config<2, 0x07>>(n),
                Some(SmallDegreeGemmRoute::Grouped { coefficients: 4 })
            );
        }
    }
}

#[test]
fn large_cubic_square_groups_two_coefficients() {
    let caches = tuning::host_caches();
    if caches.l2 / 2 < 1024 * 1024 && caches.l2 / 4 >= 256 * caches.line && caches.line <= 128 {
        assert_eq!(
            square_product::<Config<3, 0x0b>>(1024),
            Some(SmallDegreeGemmRoute::Grouped { coefficients: 2 })
        );
    }
}

#[test]
fn large_prime_degree_square_uses_crt() {
    let caches = tuning::host_caches();
    if caches.line <= 128 && (512 << 10..2 << 20).contains(&caches.l2) {
        assert_eq!(
            square_product::<Config<5, 0x25>>(1024),
            Some(SmallDegreeGemmRoute::Crt)
        );
        assert_eq!(
            square_product::<Config<5, 0x29>>(1025),
            Some(SmallDegreeGemmRoute::Crt)
        );
    }
}

#[test]
fn large_composite_degree_square_uses_tower() {
    let caches = tuning::host_caches();
    if caches.line <= 128 && (512 << 10..2 << 20).contains(&caches.l2) {
        assert_eq!(
            square_product::<Config<6, 0x43>>(1024),
            Some(SmallDegreeGemmRoute::Tower)
        );
        assert_eq!(
            square_product::<Config<6, 0x61>>(1025),
            Some(SmallDegreeGemmRoute::Tower)
        );
    }
}

#[test]
fn extension_product_boundaries_match_wide() {
    for n in [0, 1, 63, 64, 65] {
        square_product::<Config<5, 0x25>>(n);
        square_product::<Config<6, 0x61>>(n);
        square_product::<ScalarDispatch<Config<5, 0x25>>>(n);
        square_product::<ScalarDispatch<Config<6, 0x61>>>(n);
    }
}

#[test]
fn large_septic_squares_use_single_coefficient_tables() {
    let caches = tuning::host_caches();
    if caches.line <= 128 && (512 << 10..2 << 20).contains(&caches.l2) {
        let single = Some(SmallDegreeGemmRoute::Grouped { coefficients: 1 });
        assert_eq!(square_product::<Config<7, 0x83>>(1024), single);
        assert_eq!(square_product::<Config<7, 0x89>>(1025), single);
    }
}

#[test]
fn scalar_square_hook_declines_without_writing() {
    fn check<Cfg: Gf2mWideConfig<1>>(n: usize) {
        type F<C> = Gf2mByte<ScalarDispatch<C>>;
        let input = vec![F::<Cfg>::new(1); n * n];
        let mut part = Default::default();
        for scratch in [None, Some(&mut part)] {
            let mut out = vec![F::<Cfg>::new(3); n * n];
            assert!(!F::<Cfg>::try_simd_gemm_row_major(
                gf2_core::reference::Routes::AUTOMATIC,
                &input,
                &input,
                n,
                n,
                n,
                &mut out,
                scratch
            ));
            assert!(out.iter().all(|v| v.value() == 3));
            assert_eq!(
                take_small_degree_gemm_route(),
                Some(SmallDegreeGemmRoute::Baseline)
            );
        }
    }
    check::<Config<2, 0x07>>(1024);
    check::<Config<3, 0x0b>>(1024);
    check::<Config<4, 0x13>>(1024);
    check::<Config<5, 0x25>>(1024);
    check::<Config<6, 0x61>>(1024);
}

support::fresh_tuning_test!(
    extension_products_reuse_the_lent_leaf_buffers,
    {
        use gf2_core::field::panel_gemm::{release_thread_scratch, retained_thread_scratch_bytes};

        fn check<Cfg: Gf2mWideConfig<1>>(route: SmallDegreeGemmRoute) {
            release_thread_scratch();
            let mut retained = 0;
            for n in [1025usize, 1024] {
                let ones =
                    FieldMatrix::from_row_major(n, n, vec![Gf2mByte::<Cfg>::new(1); n * n].into());
                let product = gemm(&ones, &ones);
                assert_eq!(take_small_degree_gemm_route(), Some(route));
                assert!(product
                    .into_row_major()
                    .as_slice()
                    .iter()
                    .all(|v| usize::from(v.value()) == n % 2));
                let idle = retained_thread_scratch_bytes();
                // Both projections and the result coexist with the packed left indices.
                assert!(idle >= 3 * n * n + n * n.div_ceil(4));
                if retained != 0 {
                    assert_eq!(idle, retained);
                }
                retained = idle;
            }
            release_thread_scratch();
            assert_eq!(retained_thread_scratch_bytes(), 0);
        }

        let mut selectors = super::CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors
            .gemm
            .with_panel_workspace_retention_bytes(Some(usize::MAX))
            .with_skinny_output(SkinnyOutputGemm {
                max_bytes: NonZeroUsize::new(512 << 10),
                slab_bytes: NonZeroUsize::new(128 << 10),
                ..SkinnyOutputGemm::default()
            });
        tuning::install(support::prepared_core(super::CoreTuning::from_selectors(
            selectors,
        )))
        .unwrap();
        if tuning::host_caches().line <= 128 {
            check::<Config<5, 0x25>>(SmallDegreeGemmRoute::Crt);
            check::<Config<6, 0x43>>(SmallDegreeGemmRoute::Tower);
        }
    },
    extension_products_require_resident_leaf_tables,
    {
        let caches = tuning::host_caches();
        if caches.line == 64 && (512 << 10..2 << 20).contains(&caches.l2) {
            // A full byte index selects 256 entries in each extension leaf.
            super::install_skinny_output(SkinnyOutputGemm {
                slab_bytes: NonZeroUsize::new(256 * caches.line - 1),
                ..SkinnyOutputGemm::default()
            });
            let single = Some(SmallDegreeGemmRoute::Grouped { coefficients: 1 });
            assert_eq!(square_product::<Config<5, 0x25>>(1024), single);
            assert_eq!(square_product::<Config<6, 0x43>>(1024), single);
        }
    },
    forced_baseline_bypasses_large_single_coefficient_tables,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            route: SkinnyOutputRoute::Baseline,
            ..SkinnyOutputGemm::default()
        });
        type F = Gf2mByte<Config<7, 0x83>>;
        let zeros = FieldMatrix::<F>::zeros(1024, 1024);
        assert_eq!(gemm(&zeros, &zeros), zeros);
        assert_eq!(
            take_small_degree_gemm_route(),
            Some(SmallDegreeGemmRoute::Baseline)
        );
    },
    wide_and_byte_carriers_share_the_blocked_fallback,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            route: SkinnyOutputRoute::Baseline,
            ..SkinnyOutputGemm::default()
        });

        fn check<Cfg: Gf2mWideConfig<1>>() {
            let mask = ((1u16 << Cfg::M) - 1) as u8;
            let operand = |seed, len| {
                seeded_bytes(seed, len)
                    .into_iter()
                    .map(|x| x & mask)
                    .collect::<Vec<_>>()
            };
            let shapes = [0, 1, 63, 64, 65]
                .into_iter()
                .flat_map(|n| [(n, n, n), (n, 3, 7), (3, n, 7), (3, 7, n)])
                .chain([(63, 64, 65)]);
            for shape @ (m, k, n) in shapes {
                let a = operand(0x9eed_0041, m * k);
                let b = operand(0x9eed_0042, k * n);
                check_product::<Cfg>(shape, &a, &b, || {
                    assert_eq!(
                        take_last_gf256_gemm_route().is_some(),
                        reaches_the_hook(shape),
                        "degree {}, shape {shape:?}",
                        Cfg::M
                    );
                });
                check_product::<ScalarDispatch<Cfg>>(shape, &a, &b, || {
                    assert_eq!(take_last_gf256_gemm_route(), None);
                });
            }
        }

        for_each_config!(check);
        check::<Poly11b>();
        check::<Poly11d>();
    },
    forced_single_square_products_match_wide,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            ..SkinnyOutputGemm::default()
        });
        check_square_boundaries();
        assert_eq!(
            square_product::<Config<4, 0x13>>(1025),
            Some(SmallDegreeGemmRoute::NewtonJohn)
        );
    },
    square_admission_uses_the_forced_tile_width_override,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            slab_bytes: NonZeroUsize::new(64 << 10),
            ..SkinnyOutputGemm::default()
        });
        let caches = tuning::host_caches();
        if caches.l2 / 2 >= 257 * 257 && caches.l1d / 2 >= 17 * 16 * 8 {
            assert_eq!(
                square_product::<Config<4, 0x13>>(257),
                Some(SmallDegreeGemmRoute::NewtonJohn)
            );
        }
    },
    pair_plan_uses_the_overridden_private_cache_budget,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            min_rows: NonZeroUsize::new(1),
            max_bytes: NonZeroUsize::new(35 << 10),
            ..SkinnyOutputGemm::default()
        });
        if tuning::host_caches().line == 64 {
            assert_eq!(
                square_product::<Config<4, 0x13>>(257),
                Some(SmallDegreeGemmRoute::Grouped { coefficients: 2 })
            );
            // Reuse a larger slab of nonzero keys for an odd, all-zero left input.
            type Byte = Gf2mByte<Config<4, 0x13>>;
            let mut part = Default::default();
            for (n, value) in [(259, 1), (257, 0)] {
                let left = vec![Byte::new(value); n * n];
                let right = vec![Byte::new(1); n * n];
                for scratch in [None, Some(&mut part)] {
                    let mut out = vec![Byte::new(15); n * n];
                    assert!(Byte::try_simd_gemm_row_major(
                        gf2_core::reference::Routes::AUTOMATIC,
                        &left,
                        &right,
                        n,
                        n,
                        n,
                        &mut out,
                        scratch
                    ));
                    assert_eq!(out, left);
                    assert_eq!(
                        take_small_degree_gemm_route(),
                        Some(SmallDegreeGemmRoute::Grouped { coefficients: 2 })
                    );
                }
            }
        }
    },
    grouped_admission_respects_whole_output_width,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            max_cols: NonZeroUsize::new(128),
            ..SkinnyOutputGemm::default()
        });
        assert_eq!(
            square_product::<Config<4, 0x13>>(1024),
            Some(SmallDegreeGemmRoute::Baseline)
        );
    },
    grouped_admission_requires_a_resident_table,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            slab_bytes: NonZeroUsize::new(127),
            ..SkinnyOutputGemm::default()
        });
        assert_eq!(
            square_product::<Config<4, 0x13>>(1024),
            Some(SmallDegreeGemmRoute::Baseline)
        );
    },
    quadratic_slab_override_selects_three_coefficients,
    {
        super::install_skinny_output(SkinnyOutputGemm {
            slab_bytes: NonZeroUsize::new(4 << 10),
            max_bytes: NonZeroUsize::new(32 << 10),
            ..SkinnyOutputGemm::default()
        });
        if tuning::host_caches().line == 64 {
            assert_eq!(
                square_product::<Config<2, 0x07>>(257),
                Some(SmallDegreeGemmRoute::Grouped { coefficients: 3 })
            );
        }
    }
);

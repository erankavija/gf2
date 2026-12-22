//! Shared binary-extension dense product conformance. The GF(2^8)
//! split-table lane for `Gf2mElement` and single-word `Gf2mWide<1, Cfg>`
//! must agree with the route taken when a field's scalar choice
//! ([`Gf2mField::with_scalar_dispatch`] or [`ScalarDispatch`]) declines the
//! dispatch, and with a schoolbook product that names no gf2-core
//! arithmetic, under the 0x11B and 0x11D reduction polynomials. The same
//! oracle covers the bit-sliced byte product and one-word fields of degrees
//! 2 through 7.

#![cfg(feature = "test-support")]

#[path = "support/carrier_families.rs"]
mod carriers;
#[path = "support/gemm_hooks.rs"]
mod gemm_hooks;
#[path = "gf256_gemm_conformance/skinny_route.rs"]
mod skinny_route;
#[path = "gf256_gemm_conformance/small_degree.rs"]
mod small_degree;
#[path = "support/core_tuning.rs"]
mod support;

use std::num::NonZeroUsize;

use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    last_gf256_table_lane, take_last_gf256_gemm_route, with_gf256_classical_for_test,
    Gf256GemmRoute, Gf2mElement, Gf2mElement_, Gf2mField, Gf2mField_, Gf2mWide, Gf2mWideConfig,
    Poly11b, Poly11d, ScalarDispatch, GF256_SCALAR_LANE, GF256_TABLE_LANE,
};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning, SkinnyOutputGemm, SkinnyOutputRoute};

/// The reduction polynomial `x^8 + x^4 + x^3 + x + 1`, low eight bits.
const POLY_11B: u8 = 0x1b;

/// The reduction polynomial `x^8 + x^4 + x^3 + x^2 + 1`, low eight bits.
const POLY_11D: u8 = 0x1d;

const SWEEP_POLYNOMIALS: [u8; 2] = [POLY_11B, POLY_11D];

/// GF(2^16), a single-word configuration the dispatch declines on degree.
struct Gf2m16Cfg;
impl Gf2mWideConfig<1> for Gf2m16Cfg {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [0x002d];
}

/// GF(2^256), a multi-word configuration the dispatch declines on width.
struct Gf2m256Cfg;
impl Gf2mWideConfig<4> for Gf2m256Cfg {
    const M: usize = 256;
    const MODULUS: [u64; 4] = [0x425, 0, 0, 0];
}

/// Independent bit-serial polynomial product and long division.
fn schoolbook_product(c: u64, v: u64, degree: usize, modulus: u64) -> u64 {
    let mut product = 0;
    for bit in 0..degree {
        if (v >> bit) & 1 == 1 {
            product ^= c << bit;
        }
    }
    for bit in (degree..2 * degree - 1).rev() {
        if product & (1u64 << bit) != 0 {
            product ^= modulus << (bit - degree);
        }
    }
    product
}

fn binary_schoolbook_gemm(
    a: &[u8],
    b: &[u8],
    shape: (usize, usize, usize),
    degree: usize,
    modulus: u16,
) -> Vec<u8> {
    schoolbook_gemm_words(
        |i| u64::from(a[i]),
        |i| u64::from(b[i]),
        shape,
        degree,
        u64::from(modulus),
    )
    .into_iter()
    .map(|x| x as u8)
    .collect()
}

fn schoolbook_gemm_words(
    a: impl Fn(usize) -> u64,
    b: impl Fn(usize) -> u64,
    shape: (usize, usize, usize),
    degree: usize,
    modulus: u64,
) -> Vec<u64> {
    let (m, k, n) = shape;
    let mut out = vec![0; m * n];
    for i in 0..m {
        for j in 0..n {
            let mut cell = 0;
            for p in 0..k {
                cell ^= schoolbook_product(a(i * k + p), b(p * n + j), degree, modulus);
            }
            out[i * n + j] = cell;
        }
    }
    out
}

fn schoolbook_gemm(a: &[u8], b: &[u8], shape: (usize, usize, usize), reduction_low: u8) -> Vec<u8> {
    binary_schoolbook_gemm(a, b, shape, 8, 0x100 | u16::from(reduction_low))
}

fn seeded_bytes(seed: u64, count: usize) -> Vec<u8> {
    let mut state = seed;
    (0..count)
        .map(|_| gf2_core::rng::splitmix64(&mut state) as u8)
        .collect()
}

/// Shapes the sweep covers: every `m`, `k`, `n` in 0 through 3, then shapes at
/// and above the product traversal's 32-row by 64-column tiling boundary.
fn conformance_shapes() -> Vec<(usize, usize, usize)> {
    let mut shapes = Vec::new();
    for m in 0..=3 {
        for k in 0..=3 {
            for n in 0..=3 {
                shapes.push((m, k, n));
            }
        }
    }
    shapes.extend([
        (5, 7, 3),
        (8, 8, 8),
        (32, 32, 64),
        (33, 17, 65),
        (40, 24, 72),
    ]);
    shapes
}

fn element_field(reduction_low: u8) -> Gf2mField {
    Gf2mField::new(8, 0x100 | u64::from(reduction_low))
}

/// A `rows × cols` runtime-context matrix over `bytes` in row-major order.
fn element_matrix(
    field: &Gf2mField,
    rows: usize,
    cols: usize,
    bytes: &[u8],
) -> FieldMatrix<Gf2mElement> {
    let mut matrix = FieldMatrix::new(rows, cols, field.element(0));
    for i in 0..rows {
        for j in 0..cols {
            matrix.set(i, j, field.element(u64::from(bytes[i * cols + j])));
        }
    }
    matrix
}

fn element_bytes(matrix: &FieldMatrix<Gf2mElement>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(matrix.rows() * matrix.cols());
    for i in 0..matrix.rows() {
        for j in 0..matrix.cols() {
            bytes.push(matrix.get(i, j).value() as u8);
        }
    }
    bytes
}

/// A `rows × cols` single-word wide matrix over `bytes` in row-major order.
fn wide_matrix<Cfg: Gf2mWideConfig<1>>(
    rows: usize,
    cols: usize,
    bytes: &[u8],
) -> FieldMatrix<Gf2mWide<1, Cfg>> {
    let mut matrix = FieldMatrix::new(rows, cols, Gf2mWide::<1, Cfg>::from_u64(0));
    for i in 0..rows {
        for j in 0..cols {
            matrix.set(
                i,
                j,
                Gf2mWide::<1, Cfg>::from_u64(u64::from(bytes[i * cols + j])),
            );
        }
    }
    matrix
}

#[test]
fn binary_gemm_hook_workspace_conformance() {
    use gf2_core::gf2m::Gf256;

    fn check<F: FiniteField>(
        orders: &[usize],
        degree: usize,
        reduction: u64,
        element: impl Fn(u64) -> F,
    ) {
        let modulus = (1 << degree) | reduction;
        let mask = (1 << degree) - 1;
        let cases = orders.iter().flat_map(|&n| {
            let words = |mut seed| {
                (0..n * n)
                    .map(|_| gf2_core::rng::splitmix64(&mut seed) & mask)
                    .collect::<Vec<_>>()
            };
            let mut left = words(0x9eed_0011);
            if n > 0 {
                left[n * (n - 1)..].fill(0);
            }
            let right = words(0x9eed_0012);
            let other = words(0x9eed_0013);
            let product = |right: &[u64]| {
                schoolbook_gemm_words(|i| left[i], |i| right[i], (n, n, n), degree, modulus)
            };
            let expected = product(&right);
            let sum: Vec<_> = right.iter().zip(&other).map(|(x, y)| x ^ y).collect();
            let distributed = expected
                .iter()
                .zip(product(&other))
                .map(|(x, y)| x ^ y)
                .collect();
            let mut identity = vec![0; n * n];
            for i in 0..n {
                identity[i * n + i] = 1;
            }
            let matrix = |words: Vec<u64>| {
                FieldMatrix::from_row_major(n, n, words.into_iter().map(&element).collect())
            };
            [
                (left.clone(), right, expected),
                (left.clone(), identity, left.clone()),
                (left.clone(), vec![0; n * n], vec![0; n * n]),
                (left, sum, distributed),
            ]
            .map(|(a, b, c)| (matrix(a), matrix(b), matrix(c)))
        });
        gemm_hooks::check(cases, &element(0xc3));
    }

    let field = element_field(POLY_11D);
    let byte_orders = &[0, 1, 63, 64, 65, 128];
    let reduction = u64::from(POLY_11D);
    check(byte_orders, 8, reduction, |v| field.element(v));
    check(byte_orders, 8, reduction, Gf2mWide::<1, Poly11d>::from_u64);
    check(byte_orders, 8, reduction, |v| {
        Gf256::<Poly11d>::new(v as u8)
    });
    check(
        &carriers::ORDERS,
        carriers::Gf2m16Config::M,
        carriers::Gf2m16Config::MODULUS[0],
        carriers::Gf2m16::from_u64,
    );
    check(
        &carriers::ORDERS,
        carriers::Gf2m32Config::M,
        carriers::Gf2m32Config::MODULUS[0],
        carriers::Gf2m32::from_u64,
    );

    let other = element_field(POLY_11B);
    let mut part = Default::default();
    for lend in [false, true] {
        let mut output = [field.element(33)];
        assert!(!Gf2mElement::try_simd_gemm_classical(
            gf2_core::reference::Routes::AUTOMATIC,
            &[field.element(2)],
            &[other.element(3)],
            1,
            1,
            1,
            &mut output,
            lend.then_some(&mut part),
        ));
        assert_eq!(output, [field.element(33)]);
    }
}

fn wide_bytes<Cfg: Gf2mWideConfig<1>>(matrix: &FieldMatrix<Gf2mWide<1, Cfg>>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(matrix.rows() * matrix.cols());
    for i in 0..matrix.rows() {
        for j in 0..matrix.cols() {
            bytes.push(u8::try_from(matrix.get(i, j).words()[0]).expect("canonical GF(2^8) word"));
        }
    }
    bytes
}

/// `gemm` cannot name the zero of a runtime-context field when both factors
/// carry no storage, so the caller skips `k == 0` with `m > 0` and `n > 0`.
fn element_gemm(
    field: &Gf2mField,
    shape: (usize, usize, usize),
    left: &[u8],
    right: &[u8],
) -> Vec<u8> {
    let (m, k, n) = shape;
    let a = element_matrix(field, m, k, left);
    let b = element_matrix(field, k, n, right);
    let product = gemm(&a, &b);
    assert_eq!((product.rows(), product.cols()), (m, n));
    element_bytes(&product)
}

fn wide_gemm<Cfg: Gf2mWideConfig<1>>(
    shape: (usize, usize, usize),
    left: &[u8],
    right: &[u8],
) -> Vec<u8> {
    let (m, k, n) = shape;
    let a = wide_matrix::<Cfg>(m, k, left);
    let b = wide_matrix::<Cfg>(k, n, right);
    let product = gemm(&a, &b);
    assert_eq!((product.rows(), product.cols()), (m, n));
    wide_bytes(&product)
}

fn install_skinny_output(options: SkinnyOutputGemm) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_skinny_output(options);
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

fn byte_gemm_strip() -> usize {
    if cfg!(feature = "simd") {
        gf2_kernels_simd::gf256_region::detect().map_or(1, |backend| backend.gemm_strip)
    } else {
        1
    }
}

fn rectangular_route_conformance(options: SkinnyOutputGemm) {
    install_skinny_output(options);

    let strip = byte_gemm_strip();
    let boundary = [1, 31, 32, 33];
    let row_depth_pairs = boundary
        .into_iter()
        .flat_map(|m| boundary.into_iter().map(move |k| (m, k)))
        .chain([(33, 257), (257, 33), (257, 257)]);

    for (m, k) in row_depth_pairs {
        let left = seeded_bytes(0x9eed_0011, m * k);
        for n in [1, 4, 7, 8, 9, 31, 32, 33, 63, 64, 65] {
            let right = seeded_bytes(0x9eed_0012, k * n);
            let shape = (m, k, n);
            let unpadded = if strip > 1 && n >= strip {
                Gf256GemmRoute::Vector
            } else {
                Gf256GemmRoute::Scalar
            };
            // Auto pads a nonempty sub-strip output when the padded right
            // operand and output together fit in the packed left operand.
            let auto_pads = options.route == SkinnyOutputRoute::Auto
                && options == SkinnyOutputGemm::default()
                && (1..strip).contains(&n)
                && strip * (m + k) <= m * k;
            let wide_route =
                if (options.route == SkinnyOutputRoute::ForceSkinny && n < strip) || auto_pads {
                    Gf256GemmRoute::PaddedVector
                } else {
                    unpadded
                };

            for reduction_low in SWEEP_POLYNOMIALS {
                let expected = schoolbook_gemm(&left, &right, shape, reduction_low);
                let element = element_gemm(&element_field(reduction_low), shape, &left, &right);
                assert_eq!(last_gf256_table_lane(), GF256_TABLE_LANE);
                assert_eq!(
                    take_last_gf256_gemm_route(),
                    Some(unpadded),
                    "element {shape:?}"
                );
                assert_eq!(element, expected, "element {reduction_low:#04x} {shape:?}");

                let wide = match reduction_low {
                    POLY_11B => wide_gemm::<Poly11b>(shape, &left, &right),
                    POLY_11D => wide_gemm::<Poly11d>(shape, &left, &right),
                    _ => unreachable!(),
                };
                assert_eq!(last_gf256_table_lane(), GF256_TABLE_LANE);
                assert_eq!(
                    take_last_gf256_gemm_route(),
                    Some(wide_route),
                    "wide {shape:?}"
                );
                assert_eq!(wide, expected, "wide {reduction_low:#04x} {shape:?}");
            }
        }
    }
}

fn packed_bits(rows: usize, cols: usize, bytes: &[u8]) -> gf2_core::BitMatrix {
    let mut bits = gf2_core::BitMatrix::zeros(rows, cols);
    for (index, &bit) in bytes.iter().enumerate() {
        bits.set(index / cols, index % cols, bit != 0);
    }
    bits
}

fn binary_route_conformance(route: SkinnyOutputRoute) {
    use gf2_core::alg::m4rm::{
        m4rm_effective_schedule_observation, multiply, reset_m4rm_effective_schedule_observation,
        M4rmEffectiveScheduleObservation,
    };
    use gf2_core::compute::{ComputeBackend, CpuBackend};

    let options = SkinnyOutputGemm {
        route,
        ..SkinnyOutputGemm::default()
    };
    #[cfg(feature = "tuning-profile")]
    if route == SkinnyOutputRoute::Auto {
        // Earlier format-2 sections omit the whole skinny-output family.
        tuning::install(support::prepared_core_json(r#"{"m4rm":{"table_width":8}}"#).unwrap())
            .unwrap();
    } else {
        install_skinny_output(options);
    }
    #[cfg(not(feature = "tuning-profile"))]
    install_skinny_output(options);
    let check = |shape: (usize, usize, usize), left: &[u8], right: &[u8]| {
        let (m, k, n) = shape;
        let lhs = packed_bits(m, k, left);
        let rhs = packed_bits(k, n, right);
        let expected = packed_bits(m, n, &schoolbook_gemm(left, right, shape, POLY_11B));
        let parity = m != 0
            && k != 0
            && n != 0
            && match route {
                SkinnyOutputRoute::Auto => m >= 64 && k >= 64 && n <= 64,
                SkinnyOutputRoute::Baseline => false,
                SkinnyOutputRoute::ForceSkinny => true,
            };
        let verify = |actual| {
            // BitMatrix equality includes the final word's high padding bits.
            assert_eq!(expected, actual, "{shape:?}, {route:?}");
            let observed = m4rm_effective_schedule_observation();
            if m == 0 || k == 0 || n == 0 {
                assert_eq!(observed, M4rmEffectiveScheduleObservation::None);
            } else if parity {
                assert_eq!(
                    observed,
                    M4rmEffectiveScheduleObservation::Parity,
                    "{shape:?}, {route:?}"
                );
            } else {
                assert!(
                    matches!(observed, M4rmEffectiveScheduleObservation::Completed(_)),
                    "{shape:?}, {route:?}"
                );
            }
        };
        reset_m4rm_effective_schedule_observation();
        verify(multiply(&lhs, &rhs));
        reset_m4rm_effective_schedule_observation();
        verify(CpuBackend::new().matmul(&lhs, &rhs));
    };

    let check_cases = || {
        let shapes = conformance_shapes()
            .into_iter()
            .chain([0, 1, 8, 32, 63, 64, 65].into_iter().flat_map(|n| {
                [63, 64, 65, 255, 256, 257]
                    .into_iter()
                    .map(move |k| (3, k, n))
            }))
            .chain([(65, 65, 32), (65, 257, 8), (129, 129, 129)])
            // Every output width of one and two words reaches each column
            // block layout of the batched parity kernel.
            .chain((1..=130).map(|n| (5, 130, n)));
        for (m, k, n) in shapes {
            let residues = |seed, len| {
                seeded_bytes(seed, len)
                    .into_iter()
                    .map(|byte| byte & 1)
                    .collect::<Vec<_>>()
            };
            check(
                (m, k, n),
                &residues(0x9eed_0003, m * k),
                &residues(0x9eed_0004, k * n),
            );
        }
        let mut identity = vec![0; 65 * 65];
        for i in 0..65 {
            identity[i * 65 + i] = 1;
        }
        let mut basis = vec![0; 3 * 65];
        check((3, 65, 65), &basis, &identity);
        basis[65 + 64] = 1;
        check((3, 65, 65), &basis, &identity);
        // A second equal contribution cancels the bit in output column 64.
        identity[64] = 1;
        basis[65] = 1;
        check((3, 65, 65), &basis, &identity);
    };
    #[cfg(feature = "parallel")]
    for workers in [1, 4] {
        gf2_core::compute::field::run_in_dedicated_parallel_pool(workers, check_cases);
    }
    #[cfg(not(feature = "parallel"))]
    check_cases();
}

fn check_byte_squares<Cfg: Gf2mWideConfig<1>>(poly: u8) {
    use gf2_core::gf2m::Gf256;

    fn matrix<C: Gf2mWideConfig<1>>(m: usize, n: usize, x: &[u8]) -> FieldMatrix<Gf256<C>> {
        FieldMatrix::from_row_major(m, n, Gf256::from_byte_vec(x.to_vec()).into())
    }

    let shapes = [0, 1, 63, 64, 65, 128]
        .map(|n| (n, n, n))
        .into_iter()
        .chain([(63, 64, 64), (64, 65, 64), (64, 64, 63), (65, 67, 69)]);
    let cases: Vec<_> = shapes
        .map(|shape @ (m, k, n)| {
            let a = seeded_bytes(0x9eed_0017, m * k);
            let b = seeded_bytes(0x9eed_0018, k * n);
            let expected = schoolbook_gemm(&a, &b, shape, poly);
            (shape, a, b, expected)
        })
        .collect();
    let check = |workers| {
        for &((m, k, n), ref a, ref b, ref expected) in &cases {
            let _ = take_last_gf256_gemm_route();
            let scalar = gemm(
                &matrix::<ScalarDispatch<Cfg>>(m, k, a),
                &matrix::<ScalarDispatch<Cfg>>(k, n, b),
            );
            assert_eq!(take_last_gf256_gemm_route(), None);
            assert_eq!(
                Gf256::as_byte_slice(scalar.into_row_major().as_slice()),
                expected
            );

            let product = gemm(&matrix::<Cfg>(m, k, a), &matrix::<Cfg>(k, n, b));
            let route = take_last_gf256_gemm_route();
            assert_eq!(product.shape(), (m, n));
            assert_eq!(
                Gf256::as_byte_slice(product.into_row_major().as_slice()),
                expected
            );
            assert_eq!(route.is_some(), reaches_the_hook((m, k, n)));
            assert_eq!(
                route == Some(Gf256GemmRoute::Karatsuba),
                m == k && k == n && matches!(n, 64 | 128),
                "poly {poly:#x}, {m}×{k}×{n}, {workers} workers"
            );
        }
    };
    #[cfg(feature = "parallel")]
    for workers in [1, 2, 3, 4, 5, 6, 12] {
        gf2_core::compute::field::run_in_dedicated_parallel_pool(workers, || check(workers));
    }
    #[cfg(not(feature = "parallel"))]
    check(1);
}

support::fresh_tuning_test!(
    bit_sliced_byte_products_match_schoolbook_and_scalar,
    {
        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors
            .gemm
            .with_sliced_karatsuba_min_order(NonZeroUsize::new(64));
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            selectors,
        )))
        .unwrap();
        check_byte_squares::<Poly11b>(POLY_11B);
        check_byte_squares::<Poly11d>(POLY_11D);
    },
    forced_byte_row_grain_and_padding_preserve_the_product,
    {
        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors
            .gemm
            .with_gf256_gemm_padding_lines(NonZeroUsize::new(3));
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            selectors,
        )))
        .unwrap();
        gf2_core::field::matrix::force_gemm_task_rows(NonZeroUsize::new(7));
        byte_row_partitions_preserve_every_output_at_each_pool_width();
    },
    forced_strided_schur_products_use_newton_john,
    {
        install_skinny_output(SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            ..SkinnyOutputGemm::default()
        });
        check_strided_schur_products();
    },
    binary_parity_auto_matches_schoolbook,
    { binary_route_conformance(SkinnyOutputRoute::Auto) },
    binary_parity_baseline_matches_schoolbook,
    { binary_route_conformance(SkinnyOutputRoute::Baseline) },
    binary_parity_forced_matches_schoolbook,
    { binary_route_conformance(SkinnyOutputRoute::ForceSkinny) },
    skinny_gemm_force_matches_the_schoolbook_product,
    {
        rectangular_route_conformance(SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            max_bytes: NonZeroUsize::new(1),
            ..SkinnyOutputGemm::default()
        });
    },
    skinny_gemm_baseline_matches_the_schoolbook_product,
    {
        rectangular_route_conformance(SkinnyOutputGemm {
            route: SkinnyOutputRoute::Baseline,
            ..SkinnyOutputGemm::default()
        });
    },
    skinny_gemm_auto_matches_the_schoolbook_product,
    {
        rectangular_route_conformance(SkinnyOutputGemm::default());
    }
);

#[test]
#[ignore = "slow: opt-in release indication for the padded byte strip"]
fn gf256_padding_indication() {
    use std::hint::black_box;
    use std::time::Instant;

    let Ok(mode) = std::env::var("GF2_GF256_PADDING_ROUTE") else {
        return;
    };
    let (route, expected) = match mode.as_str() {
        "baseline" => (SkinnyOutputRoute::Baseline, Gf256GemmRoute::Scalar),
        "force" => (SkinnyOutputRoute::ForceSkinny, Gf256GemmRoute::PaddedVector),
        _ => panic!("GF2_GF256_PADDING_ROUTE must be baseline or force"),
    };
    let strip = byte_gemm_strip();
    assert!(strip > 1, "the indication requires the AVX2 byte backend");
    let options = SkinnyOutputGemm {
        route,
        ..SkinnyOutputGemm::default()
    };
    #[cfg(feature = "tuning-profile")]
    if route == SkinnyOutputRoute::Auto {
        // Earlier format-2 sections omit the whole skinny-output family.
        tuning::install(support::prepared_core_json(r#"{"m4rm":{"table_width":8}}"#).unwrap())
            .unwrap();
    } else {
        install_skinny_output(options);
    }
    #[cfg(not(feature = "tuning-profile"))]
    install_skinny_output(options);

    let host = std::env::var("HOSTNAME").expect("set HOSTNAME for the indication");
    let (m, k) = (1024, 1024);
    let (seed_a, seed_b) = (0x9eed_0013, 0x9eed_0014);
    let a = wide_matrix::<Poly11d>(m, k, &seeded_bytes(seed_a, m * k));
    println!(
        "indication host={host} modulus=0x11d route={mode} m={m} k={k} seeds={seed_a:#x},{seed_b:#x}"
    );
    for n in 1..strip {
        let b = wide_matrix::<Poly11d>(k, n, &seeded_bytes(seed_b, k * n));
        let product = || drop(black_box(gemm(black_box(&a), black_box(&b))));
        for _ in 0..3 {
            product();
        }
        assert_eq!(take_last_gf256_gemm_route(), Some(expected), "width {n}");
        let mut samples = [0; 9];
        for sample in &mut samples {
            let start = Instant::now();
            product();
            *sample = start.elapsed().as_nanos();
        }
        samples.sort_unstable();
        println!("n={n} median_ns={}", samples[samples.len() / 2]);
    }
}

#[test]
fn byte_row_partitions_preserve_every_output_at_each_pool_width() {
    #[cfg(feature = "parallel")]
    use gf2_core::compute::field::run_in_dedicated_parallel_pool;
    use gf2_core::gf2m::Gf256GemmBlocking;

    let field = element_field(POLY_11D);
    for (m, k, n) in [
        (0, 1, 63),
        (1, 63, 64),
        (63, 65, 65),
        (64, 65, 63),
        (65, 63, 64),
        (9, 257, 2048),
    ] {
        let a = seeded_bytes(0x9eed_0015, m * k);
        let b = seeded_bytes(0x9eed_0016, k * n);
        let expected = schoolbook_gemm(&a, &b, (m, k, n), POLY_11D);
        let blocking = Gf256GemmBlocking::new(
            NonZeroUsize::new(if n == 2048 { 256 } else { 7 }).unwrap(),
            NonZeroUsize::new(32).unwrap(),
            NonZeroUsize::new(8).unwrap(),
        );
        let check = || {
            for scalar in [false, true] {
                let mut c = vec![0xa5; m * n];
                field
                    .clone()
                    .with_scalar_dispatch(scalar)
                    .gf256_gemm_with(m, k, n, &a, &b, &mut c, blocking);
                assert_eq!(c, expected);
            }
        };
        check();
        #[cfg(feature = "parallel")]
        for workers in [1, 2, 3, 6] {
            run_in_dedicated_parallel_pool(workers, check);
        }
    }
}

/// Whether a shape reaches the whole-product hook at all: `gemm` answers the
/// degenerate shapes before offering the product.
fn reaches_the_hook(shape: (usize, usize, usize)) -> bool {
    shape.0 > 0 && shape.1 > 0 && shape.2 > 0
}

fn element_shape_is_defined(shape: (usize, usize, usize)) -> bool {
    shape.1 > 0 || shape.0 == 0 || shape.2 == 0
}

#[test]
fn the_element_product_agrees_with_the_path_without_the_table() {
    for reduction_low in SWEEP_POLYNOMIALS {
        let field = element_field(reduction_low);
        let scalar_field = field.clone().with_scalar_dispatch(true);
        for shape in conformance_shapes() {
            if !element_shape_is_defined(shape) {
                continue;
            }
            let (m, k, n) = shape;
            let left = seeded_bytes(0x9eed_0001 ^ u64::from(reduction_low), m * k);
            let right = seeded_bytes(0x9eed_0002 ^ u64::from(reduction_low), k * n);

            let without = element_gemm(&scalar_field, shape, &left, &right);
            let with = element_gemm(&field, shape, &left, &right);

            assert_eq!(
                with, without,
                "poly {reduction_low:#04x}, shape {m}x{k}x{n}"
            );
            assert_eq!(
                with,
                schoolbook_gemm(&left, &right, shape, reduction_low),
                "poly {reduction_low:#04x}, shape {m}x{k}x{n} against the schoolbook oracle"
            );
        }
    }
}

#[test]
fn the_wide_product_agrees_with_the_path_without_the_table() {
    for shape in conformance_shapes() {
        let (m, k, n) = shape;
        let left = seeded_bytes(0x9eed_0003, m * k);
        let right = seeded_bytes(0x9eed_0004, k * n);

        let without_b = wide_gemm::<ScalarDispatch<Poly11b>>(shape, &left, &right);
        let without_d = wide_gemm::<ScalarDispatch<Poly11d>>(shape, &left, &right);
        let with_b = wide_gemm::<Poly11b>(shape, &left, &right);
        let with_d = wide_gemm::<Poly11d>(shape, &left, &right);

        assert_eq!(with_b, without_b, "0x11B, shape {m}x{k}x{n}");
        assert_eq!(with_d, without_d, "0x11D, shape {m}x{k}x{n}");
        assert_eq!(
            with_b,
            schoolbook_gemm(&left, &right, shape, POLY_11B),
            "0x11B, shape {m}x{k}x{n} against the schoolbook oracle"
        );
        assert_eq!(
            with_d,
            schoolbook_gemm(&left, &right, shape, POLY_11D),
            "0x11D, shape {m}x{k}x{n} against the schoolbook oracle"
        );
    }
}

#[test]
fn the_two_representations_agree_with_each_other_over_both_polynomials() {
    for shape in conformance_shapes() {
        if !element_shape_is_defined(shape) {
            continue;
        }
        let (m, k, n) = shape;
        let left = seeded_bytes(0x9eed_0005, m * k);
        let right = seeded_bytes(0x9eed_0006, k * n);

        assert_eq!(
            element_gemm(&element_field(POLY_11B), shape, &left, &right),
            wide_gemm::<Poly11b>(shape, &left, &right),
            "0x11B, shape {m}x{k}x{n}"
        );
        assert_eq!(
            element_gemm(&element_field(POLY_11D), shape, &left, &right),
            wide_gemm::<Poly11d>(shape, &left, &right),
            "0x11D, shape {m}x{k}x{n}"
        );
    }
}

#[test]
fn a_zero_operand_gives_the_zero_matrix() {
    let shape = (9usize, 7usize, 5usize);
    let (m, k, n) = shape;
    let values = seeded_bytes(0x9eed_0007, m * k.max(n));
    let zeros = vec![0u8; k * n.max(m)];

    for reduction_low in SWEEP_POLYNOMIALS {
        let field = element_field(reduction_low);
        assert_eq!(
            element_gemm(&field, shape, &values[..m * k], &zeros[..k * n]),
            vec![0u8; m * n]
        );
        assert_eq!(
            element_gemm(&field, (k, m, n), &zeros[..k * m], &values[..m * n]),
            vec![0u8; k * n]
        );
    }
    assert_eq!(
        wide_gemm::<Poly11d>(shape, &values[..m * k], &zeros[..k * n]),
        vec![0u8; m * n]
    );
}

#[test]
fn an_identity_operand_reproduces_the_other_operand() {
    let (m, k, n) = (9usize, 9usize, 9usize);
    let values = seeded_bytes(0x9eed_0008, m * k);
    let mut identity = vec![0u8; k * n];
    for i in 0..k {
        identity[i * n + i] = 1;
    }

    for reduction_low in SWEEP_POLYNOMIALS {
        let field = element_field(reduction_low);
        assert_eq!(
            element_gemm(&field, (m, k, n), &values, &identity),
            values,
            "poly {reduction_low:#04x}, A · I"
        );
        assert_eq!(
            element_gemm(&field, (m, k, n), &identity, &values),
            values,
            "poly {reduction_low:#04x}, I · A"
        );
    }
    assert_eq!(wide_gemm::<Poly11d>((m, k, n), &values, &identity), values);
    assert_eq!(wide_gemm::<Poly11d>((m, k, n), &identity, &values), values);
}

#[test]
fn a_single_column_operand_gives_the_schoolbook_dot_products() {
    let shape = (11usize, 13usize, 1usize);
    let (m, k, n) = shape;
    let left = seeded_bytes(0x9eed_0009, m * k);
    let right = seeded_bytes(0x9eed_000a, k * n);

    for reduction_low in SWEEP_POLYNOMIALS {
        let expected = schoolbook_gemm(&left, &right, shape, reduction_low);
        assert_eq!(expected.len(), m);
        assert_eq!(
            element_gemm(&element_field(reduction_low), shape, &left, &right),
            expected,
            "poly {reduction_low:#04x}"
        );
    }
    assert_eq!(
        wide_gemm::<Poly11b>(shape, &left, &right),
        schoolbook_gemm(&left, &right, shape, POLY_11B)
    );
    assert_eq!(
        wide_gemm::<Poly11d>(shape, &left, &right),
        schoolbook_gemm(&left, &right, shape, POLY_11D)
    );
}

#[test]
fn the_table_lane_accepts_both_single_word_gf256_representations() {
    let shape = (9usize, 7usize, 5usize);
    let (m, k, n) = shape;
    let left = seeded_bytes(0x9eed_000b, m * k);
    let right = seeded_bytes(0x9eed_000c, k * n);

    let _ = element_gemm(&element_field(POLY_11D), shape, &left, &right);
    let element_lane = last_gf256_table_lane();
    let _ = wide_gemm::<Poly11d>(shape, &left, &right);
    let wide_lane = last_gf256_table_lane();

    let scalar_field = element_field(POLY_11D).with_scalar_dispatch(true);
    let _ = element_gemm(&scalar_field, shape, &left, &right);
    let forced_element_lane = last_gf256_table_lane();
    let _ = wide_gemm::<ScalarDispatch<Poly11d>>(shape, &left, &right);
    let forced_wide_lane = last_gf256_table_lane();

    assert_eq!(element_lane, GF256_TABLE_LANE);
    assert_eq!(wide_lane, GF256_TABLE_LANE);
    assert_eq!(forced_element_lane, GF256_SCALAR_LANE);
    assert_eq!(forced_wide_lane, GF256_SCALAR_LANE);
}

#[cfg(feature = "parallel")]
#[test]
fn parallel_base_products_return_their_gf256_records() {
    use gf2_core::field::matrix::observe_gemm;
    use gf2_core::field::panel_gemm::parallel_base_products;

    let field = Gf2mField::gf256();
    let a = FieldMatrix::new(1, 1, field.one());
    let wide = FieldMatrix::new(1, 64, field.one());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    for (first, last) in [(&wide, &a), (&a, &wide)] {
        let expected = gemm(&a, last);
        let route = take_last_gf256_gemm_route().unwrap();
        let (products, records) = pool.install(|| {
            let (products, _) =
                observe_gemm(|| parallel_base_products(&[(&a, first), (&a, last)], true, None));
            (
                products,
                (last_gf256_table_lane(), take_last_gf256_gemm_route()),
            )
        });
        assert_eq!(products, [first.clone(), expected]);
        assert_eq!(records, (GF256_TABLE_LANE, Some(route)));
    }
}

#[test]
fn every_shape_that_reaches_the_hook_takes_the_table_lane() {
    for shape in conformance_shapes() {
        if !reaches_the_hook(shape) {
            continue;
        }
        let (m, k, n) = shape;
        let left = seeded_bytes(0x9eed_000d, m * k);
        let right = seeded_bytes(0x9eed_000e, k * n);

        let _ = element_gemm(&element_field(POLY_11B), shape, &left, &right);
        assert_eq!(
            last_gf256_table_lane(),
            GF256_TABLE_LANE,
            "element, shape {m}x{k}x{n}"
        );
        let _ = wide_gemm::<Poly11b>(shape, &left, &right);
        assert_eq!(
            last_gf256_table_lane(),
            GF256_TABLE_LANE,
            "wide, shape {m}x{k}x{n}"
        );
    }
}

fn naive_gemm<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> Vec<F> {
    let mut out = Vec::with_capacity(a.rows() * b.cols());
    for i in 0..a.rows() {
        for j in 0..b.cols() {
            let mut cell = a.get(i, 0).zero_like();
            for p in 0..a.cols() {
                cell += a.get(i, p) * b.get(p, j);
            }
            out.push(cell);
        }
    }
    out
}

/// Builds two matrices of the given shape from a seeded value pattern, takes
/// their product, and returns it beside the naive product and the lane the
/// call reported.
fn declined_case<F: FiniteField>(
    shape: (usize, usize, usize),
    value: impl Fn(u64) -> F,
) -> (Vec<F>, Vec<F>, &'static str) {
    let (m, k, n) = shape;
    let mut a = FieldMatrix::new(m, k, value(0));
    for i in 0..m {
        for j in 0..k {
            a.set(i, j, value((i * k + j) as u64 * 7 + 1));
        }
    }
    let mut b = FieldMatrix::new(k, n, value(0));
    for i in 0..k {
        for j in 0..n {
            b.set(i, j, value((i * n + j) as u64 * 11 + 3));
        }
    }
    let product = gemm(&a, &b);
    let lane = last_gf256_table_lane();
    let mut cells = Vec::with_capacity(m * n);
    for i in 0..m {
        for j in 0..n {
            cells.push(product.get(i, j));
        }
    }
    (cells, naive_gemm(&a, &b), lane)
}

#[test]
fn another_degree_declines_and_keeps_its_result() {
    for (m, poly) in [(4usize, 0b1_0011u64), (16, 0b1_0000_0000_0010_1101)] {
        let field = Gf2mField::new(m, poly);
        let mask = (1u64 << m) - 1;
        let (product, naive, lane) = declined_case((9, 7, 5), |v| field.element(v & mask));
        assert_eq!(lane, GF256_SCALAR_LANE, "degree {m}");
        assert_eq!(product, naive, "degree {m}");
    }
}

#[test]
fn another_backing_width_declines_and_keeps_its_result() {
    let field = Gf2mField_::<u128>::new(8, 0x11d);

    let (product, naive, lane) =
        declined_case::<Gf2mElement_<u128>>((9, 7, 5), |v| field.element(u128::from(v) & 0xff));

    assert_eq!(lane, GF256_SCALAR_LANE);
    assert_eq!(product, naive);
}

#[test]
fn a_multi_word_configuration_declines_and_keeps_its_result() {
    let (product, naive, lane) = declined_case((9, 7, 5), Gf2mWide::<4, Gf2m256Cfg>::from_u64);

    assert_eq!(lane, GF256_SCALAR_LANE);
    assert_eq!(product, naive);
}

#[test]
fn a_single_word_configuration_of_another_degree_declines_and_keeps_its_result() {
    let (product, naive, lane) = declined_case((9, 7, 5), |v| {
        Gf2mWide::<1, Gf2m16Cfg>::from_u64(v & 0xffff)
    });

    assert_eq!(lane, GF256_SCALAR_LANE);
    assert_eq!(product, naive);
}

#[test]
fn the_output_keeps_its_shape_layout_and_field_handles() {
    let shape = (9usize, 7usize, 5usize);
    let (m, k, n) = shape;
    let left = seeded_bytes(0x9eed_000f, m * k);
    let right = seeded_bytes(0x9eed_0010, k * n);
    let field = element_field(POLY_11D);

    let product: FieldMatrix<Gf2mElement> = gemm(
        &element_matrix(&field, m, k, &left),
        &element_matrix(&field, k, n, &right),
    );

    assert_eq!((product.rows(), product.cols()), (m, n));
    assert_eq!(
        element_bytes(&product),
        schoolbook_gemm(&left, &right, shape, POLY_11D),
        "row-major cell order"
    );
    for i in 0..m {
        for j in 0..n {
            assert_eq!(product.get(i, j).field(), field, "cell {i},{j}");
        }
    }
}

#[test]
fn gf256_classical_availability_uses_the_field_degree() {
    let vector_backend = byte_gemm_strip() > 1;
    for poly in SWEEP_POLYNOMIALS {
        assert_eq!(
            element_field(poly)
                .element(1)
                .gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC, 32, 32, 16)
                .classical,
            vector_backend
        );
    }
    let smaller_field = Gf2mField::new(4, 0x13);
    with_gf256_classical_for_test(true, || {
        assert!(
            !smaller_field
                .element(1)
                .gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC, 32, 32, 16)
                .classical
        );
    });
    // The dynamic type alone cannot distinguish degree eight from other fields.
    assert!(
        !<Gf2mElement as FiniteField>::gemm_capability(
            gf2_core::reference::Routes::AUTOMATIC,
            0,
            0,
            0
        )
        .classical
    );
    assert_eq!(
        <Gf2mWide<1, Poly11b> as FiniteField>::gemm_capability(
            gf2_core::reference::Routes::AUTOMATIC,
            0,
            0,
            0
        )
        .classical,
        vector_backend
    );
    assert_eq!(
        <Gf2mWide<1, Poly11d> as FiniteField>::gemm_capability(
            gf2_core::reference::Routes::AUTOMATIC,
            0,
            0,
            0
        )
        .classical,
        vector_backend
    );
}

fn check_fused_and_solve<F: FiniteField>(
    poly: u8,
    minimum_rhs: usize,
    matrix: impl Fn(usize, usize, &[u8]) -> FieldMatrix<F>,
) {
    use gf2_core::field::matrix::run_gemm_axpy_dispatch_for_test;
    use gf2_core::field::triangular::{
        last_effective_trsm_panel_rows, reset_last_effective_trsm_panel_rows,
    };

    let n = 96;
    // A unit upper bidiagonal matrix, multiplied on the left by a unit
    // lower triangular matrix through invertible row additions.
    let mut left = vec![0; n * n];
    for row in 0..n {
        left[row * n + row] = 1;
        if row + 1 < n {
            left[row * n + row + 1] = 7;
        }
        if row > 0 {
            for col in 0..n {
                left[row * n + col] ^= left[(row - 1) * n + col];
            }
        }
    }
    let a = matrix(n, n, &left);
    let factors = a.clone().ple();
    let rank = factors.rank();
    let (_, l, e) = factors.into_factors();
    assert_eq!(rank, n);
    assert!(!l.get(1, 0).is_zero());
    assert!(!e.get(0, 1).is_zero());
    assert_eq!(a.get(0, 0).trsm_blocked_min_rhs(), minimum_rhs);
    for cols in [1, 16] {
        let bytes = seeded_bytes(0x9eed_0012, n * cols);
        let x = matrix(n, cols, &bytes);
        let b = matrix(n, cols, &schoolbook_gemm(&left, &bytes, (n, n, cols), poly));
        for classical in [false, true] {
            with_gf256_classical_for_test(classical, || {
                let mut out = x.clone();
                run_gemm_axpy_dispatch_for_test(&a, &x, &mut out);
                assert_eq!(out, b);
                reset_last_effective_trsm_panel_rows();
                assert_eq!(a.solve_batch(&b).as_ref(), Some(&x));
                assert_eq!(
                    last_effective_trsm_panel_rows().is_some(),
                    classical && cols >= minimum_rhs
                );
            });
        }
    }
}

#[test]
fn fused_product_and_batch_solve_preserve_both_byte_field_representations() {
    for poly in SWEEP_POLYNOMIALS {
        let field = element_field(poly);
        check_fused_and_solve(poly, 2, |r, c, bytes| element_matrix(&field, r, c, bytes));
    }
    check_fused_and_solve(POLY_11B, 1, wide_matrix::<Poly11b>);
    check_fused_and_solve(POLY_11D, 1, wide_matrix::<Poly11d>);
}

fn check_strided_schur_products() {
    fn check<F: FiniteField>(element: impl Fn(u8) -> F) {
        let (m, k, n) = (17, 33, 65);
        let mut seed = 12648430;
        let mut matrix = |rows, cols| {
            FieldMatrix::from_row_major(
                rows,
                cols,
                (0..rows * cols)
                    .map(|_| element(gf2_core::rng::splitmix64(&mut seed) as u8))
                    .collect(),
            )
        };
        let left = matrix(m + 1, k + 5);
        let right = matrix(k + 3, n + 4);
        let a = left.submat(1.., 2..2 + k);
        let b = right.submat(2..2 + k, 1..1 + n);
        let mut actual = matrix(m + 2, n + 6);
        let mut expected = actual.clone();
        for i in 0..m {
            for j in 0..n {
                for p in 0..k {
                    expected.row_mut(i + 1)[j + 3] += a.get(i, p) * b.get(p, j);
                }
            }
        }
        let _ = take_last_gf256_gemm_route();
        assert!(with_gf256_classical_for_test(true, || {
            F::try_simd_schur_update(
                gf2_core::reference::Routes::AUTOMATIC,
                &a,
                &b,
                &mut actual.submat_mut(1..1 + m, 3..3 + n),
                None,
            )
        }));
        assert_eq!(
            take_last_gf256_gemm_route().is_some(),
            F::cardinality_log2_hint() == Some(8)
                && tuning::active().gemm().skinny_output().route != SkinnyOutputRoute::ForceSkinny,
            "degree-eight Schur products use split tables unless Newton–John is forced"
        );
        assert_eq!(actual, expected);
    }
    fn carriers<Cfg: Gf2mWideConfig<1>>() {
        check(|byte| Gf2mWide::<1, Cfg>::from_u64(u64::from(byte)));
        check(gf2_core::gf2m::Gf2mByte::<Cfg>::new);
    }
    carriers::<Poly11b>();
    carriers::<Poly11d>();
    carriers::<small_degree::Config<4, 0x13>>();
}

#[test]
fn strided_schur_update_accumulates_only_the_destination_window() {
    check_strided_schur_products();
}

/// PLE, RREF and inversion results with the byte Schur and triangular-leaf
/// hooks, under one or several workers.
fn elimination_results<F: FiniteField + Send + Sync>(
    a: &FieldMatrix<F>,
    classical: bool,
    workers: usize,
) -> impl PartialEq + std::fmt::Debug {
    let run = || {
        with_gf256_classical_for_test(classical, || {
            let factors = a.clone().ple();
            let rank = factors.rank();
            let (perm, l, e) = factors.into_factors();
            (perm, l, e, rank, a.rref(), a.inv())
        })
    };
    #[cfg(feature = "parallel")]
    return rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .unwrap()
        .install(run);
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
        run()
    }
}

/// Seeded full-rank-likely and rank-deficient square byte matrices at the
/// word boundaries and at an order whose Schur updates reach the byte GEMM.
fn elimination_cases() -> Vec<(usize, Vec<u8>)> {
    let mut cases = Vec::new();
    for n in [0, 1, 63, 64, 65, 256] {
        let full = seeded_bytes(0x5eed_e11e ^ n as u64, n * n);
        // The lower half repeats the upper half, so the rank is at most ⌈n/2⌉.
        let mut deficient = full.clone();
        for i in n.div_ceil(2)..n {
            let source = i - n.div_ceil(2);
            deficient.copy_within(source * n..(source + 1) * n, i * n);
        }
        cases.push((n, full));
        cases.push((n, deficient));
    }
    cases
}

fn check_elimination_agreement<F: FiniteField + Send + Sync>(
    matrix: impl Fn(usize, usize, &[u8]) -> FieldMatrix<F>,
) {
    for (n, bytes) in elimination_cases() {
        let a = matrix(n, n, &bytes);
        let expected = elimination_results(&a, false, 1);
        for workers in [1, 4] {
            assert_eq!(
                elimination_results(&a, true, workers),
                expected,
                "order {n}, {workers} workers"
            );
        }
    }
}

#[test]
fn elimination_agrees_with_the_path_without_the_table_at_any_worker_count() {
    check_elimination_agreement(wide_matrix::<Poly11b>);
    check_elimination_agreement(wide_matrix::<Poly11d>);
    check_elimination_agreement(|rows, cols, bytes: &[u8]| {
        FieldMatrix::from_row_major(
            rows,
            cols,
            bytes
                .iter()
                .map(|&v| gf2_core::gf2m::Gf256::<Poly11d>::new(v))
                .collect(),
        )
    });
}

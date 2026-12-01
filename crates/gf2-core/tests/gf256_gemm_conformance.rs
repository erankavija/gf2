//! Shared binary-extension dense product conformance. The GF(2^8)
//! split-table lane for `Gf2mElement` and single-word `Gf2mWide<1, Cfg>`
//! must agree with the route taken when [`force_scalar_gf256_table`] declines
//! the dispatch, and with a schoolbook product that names no gf2-core
//! arithmetic, under the 0x11B and 0x11D reduction polynomials. The same
//! oracle covers one-word fields of degrees 2 through 7.

#![cfg(feature = "test-support")]

#[path = "gf256_gemm_conformance/skinny_route.rs"]
mod skinny_route;
#[path = "gf256_gemm_conformance/small_degree.rs"]
mod small_degree;
#[path = "support/core_tuning.rs"]
mod support;

use std::num::NonZeroUsize;
use std::sync::Mutex;

use gf2_core::field::inverse::solve_prefactored_for_test;
use gf2_core::field::matrix::{
    gemm, gemm_axpy_route, last_gemm_axpy_dispatch_route, reset_last_gemm_axpy_dispatch_route,
    run_gemm_axpy_dispatch_for_test, run_gemm_axpy_quiet_for_test, FieldMatrix, GemmAxpyRoute,
};
use gf2_core::field::triangular::{
    last_effective_trsm_panel_rows, reset_last_effective_trsm_panel_rows, trsm_route, TrsmRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    force_scalar_gf256_table, last_gf256_table_lane, take_last_gf256_gemm_route,
    with_gf256_classical_for_test, Gf256GemmRoute, Gf2mElement, Gf2mElement_, Gf2mField,
    Gf2mField_, Gf2mWide, Gf2mWideConfig, GF256_SCALAR_LANE, GF256_TABLE_LANE,
};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning, SkinnyOutputGemm, SkinnyOutputRoute};

/// Serialises `force_scalar_gf256_table` toggle-and-observe sections: the
/// override is process-wide, so a test asserting which lane
/// [`last_gf256_table_lane`] reports could otherwise observe another thread's
/// toggle.
static DISPATCH_LANE_MUTEX: Mutex<()> = Mutex::new(());

/// The reduction polynomial `x^8 + x^4 + x^3 + x + 1`, low eight bits.
const POLY_11B: u8 = 0x1b;

/// The reduction polynomial `x^8 + x^4 + x^3 + x^2 + 1`, low eight bits.
const POLY_11D: u8 = 0x1d;

const SWEEP_POLYNOMIALS: [u8; 2] = [POLY_11B, POLY_11D];

/// GF(2^8) under `x^8 + x^4 + x^3 + x + 1` (0x11B).
struct Gf256Poly11bCfg;
impl Gf2mWideConfig<1> for Gf256Poly11bCfg {
    const M: usize = 8;
    const MODULUS: [u64; 1] = [POLY_11B as u64];
}

/// GF(2^8) under `x^8 + x^4 + x^3 + x^2 + 1` (0x11D).
struct Gf256Poly11dCfg;
impl Gf2mWideConfig<1> for Gf256Poly11dCfg {
    const M: usize = 8;
    const MODULUS: [u64; 1] = [POLY_11D as u64];
}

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
fn schoolbook_product(c: u8, v: u8, degree: usize, modulus: u16) -> u8 {
    let mut product: u16 = 0;
    for bit in 0..degree {
        if (v >> bit) & 1 == 1 {
            product ^= u16::from(c) << bit;
        }
    }
    for bit in (degree..2 * degree - 1).rev() {
        if product & (1u16 << bit) != 0 {
            product ^= modulus << (bit - degree);
        }
    }
    product as u8
}

fn binary_schoolbook_gemm(
    a: &[u8],
    b: &[u8],
    shape: (usize, usize, usize),
    degree: usize,
    modulus: u16,
) -> Vec<u8> {
    let (m, k, n) = shape;
    let mut out = vec![0u8; m * n];
    for i in 0..m {
        for j in 0..n {
            let mut cell = 0u8;
            for p in 0..k {
                cell ^= schoolbook_product(a[i * k + p], b[p * n + j], degree, modulus);
            }
            out[i * n + j] = cell;
        }
    }
    out
}

fn schoolbook_gemm(a: &[u8], b: &[u8], shape: (usize, usize, usize), reduction_low: u8) -> Vec<u8> {
    binary_schoolbook_gemm(a, b, shape, 8, 0x100 | u16::from(reduction_low))
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn seeded_bytes(seed: u64, count: usize) -> Vec<u8> {
    let mut state = seed;
    (0..count).map(|_| splitmix64(&mut state) as u8).collect()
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
                    POLY_11B => wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right),
                    POLY_11D => wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right),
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
        tuning::install(support::prepared_core_json(r#"{"m4rm":{"small_n_max_k":8}}"#).unwrap())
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
            .chain([(65, 65, 32), (65, 257, 8), (129, 129, 129)]);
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

support::fresh_tuning_test!(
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
        tuning::install(support::prepared_core_json(r#"{"m4rm":{"small_n_max_k":8}}"#).unwrap())
            .unwrap();
    } else {
        install_skinny_output(options);
    }
    #[cfg(not(feature = "tuning-profile"))]
    install_skinny_output(options);

    let host = std::env::var("HOSTNAME").expect("set HOSTNAME for the indication");
    let (m, k) = (1024, 1024);
    let (seed_a, seed_b) = (0x9eed_0013, 0x9eed_0014);
    let a = wide_matrix::<Gf256Poly11dCfg>(m, k, &seeded_bytes(seed_a, m * k));
    println!(
        "indication host={host} modulus=0x11d route={mode} m={m} k={k} seeds={seed_a:#x},{seed_b:#x}"
    );
    for n in 1..strip {
        let b = wide_matrix::<Gf256Poly11dCfg>(k, n, &seeded_bytes(seed_b, k * n));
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
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    for reduction_low in SWEEP_POLYNOMIALS {
        let field = element_field(reduction_low);
        for shape in conformance_shapes() {
            if !element_shape_is_defined(shape) {
                continue;
            }
            let (m, k, n) = shape;
            let left = seeded_bytes(0x9eed_0001 ^ u64::from(reduction_low), m * k);
            let right = seeded_bytes(0x9eed_0002 ^ u64::from(reduction_low), k * n);

            let restore = force_scalar_gf256_table(true);
            let without = element_gemm(&field, shape, &left, &right);
            force_scalar_gf256_table(restore);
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

    drop(guard);
}

#[test]
fn the_wide_product_agrees_with_the_path_without_the_table() {
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    for shape in conformance_shapes() {
        let (m, k, n) = shape;
        let left = seeded_bytes(0x9eed_0003, m * k);
        let right = seeded_bytes(0x9eed_0004, k * n);

        let restore = force_scalar_gf256_table(true);
        let without_b = wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right);
        let without_d = wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right);
        force_scalar_gf256_table(restore);
        let with_b = wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right);
        let with_d = wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right);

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

    drop(guard);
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
            wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right),
            "0x11B, shape {m}x{k}x{n}"
        );
        assert_eq!(
            element_gemm(&element_field(POLY_11D), shape, &left, &right),
            wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right),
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
        wide_gemm::<Gf256Poly11dCfg>(shape, &values[..m * k], &zeros[..k * n]),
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
    assert_eq!(
        wide_gemm::<Gf256Poly11dCfg>((m, k, n), &values, &identity),
        values
    );
    assert_eq!(
        wide_gemm::<Gf256Poly11dCfg>((m, k, n), &identity, &values),
        values
    );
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
        wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right),
        schoolbook_gemm(&left, &right, shape, POLY_11B)
    );
    assert_eq!(
        wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right),
        schoolbook_gemm(&left, &right, shape, POLY_11D)
    );
}

#[test]
fn the_table_lane_accepts_both_single_word_gf256_representations() {
    let shape = (9usize, 7usize, 5usize);
    let (m, k, n) = shape;
    let left = seeded_bytes(0x9eed_000b, m * k);
    let right = seeded_bytes(0x9eed_000c, k * n);

    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let _ = element_gemm(&element_field(POLY_11D), shape, &left, &right);
    let element_lane = last_gf256_table_lane();
    let _ = wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right);
    let wide_lane = last_gf256_table_lane();

    let restore = force_scalar_gf256_table(true);
    let _ = element_gemm(&element_field(POLY_11D), shape, &left, &right);
    let forced_element_lane = last_gf256_table_lane();
    let _ = wide_gemm::<Gf256Poly11dCfg>(shape, &left, &right);
    let forced_wide_lane = last_gf256_table_lane();
    force_scalar_gf256_table(restore);

    drop(guard);

    assert_eq!(element_lane, GF256_TABLE_LANE);
    assert_eq!(wide_lane, GF256_TABLE_LANE);
    assert_eq!(forced_element_lane, GF256_SCALAR_LANE);
    assert_eq!(forced_wide_lane, GF256_SCALAR_LANE);
}

#[test]
fn every_shape_that_reaches_the_hook_takes_the_table_lane() {
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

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
        let _ = wide_gemm::<Gf256Poly11bCfg>(shape, &left, &right);
        assert_eq!(
            last_gf256_table_lane(),
            GF256_TABLE_LANE,
            "wide, shape {m}x{k}x{n}"
        );
    }

    drop(guard);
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
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    for (m, poly) in [(4usize, 0b1_0011u64), (16, 0b1_0000_0000_0010_1101)] {
        let field = Gf2mField::new(m, poly);
        let mask = (1u64 << m) - 1;
        let (product, naive, lane) = declined_case((9, 7, 5), |v| field.element(v & mask));
        assert_eq!(lane, GF256_SCALAR_LANE, "degree {m}");
        assert_eq!(product, naive, "degree {m}");
    }

    drop(guard);
}

#[test]
fn another_backing_width_declines_and_keeps_its_result() {
    let field = Gf2mField_::<u128>::new(8, 0x11d);
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let (product, naive, lane) =
        declined_case::<Gf2mElement_<u128>>((9, 7, 5), |v| field.element(u128::from(v) & 0xff));

    drop(guard);

    assert_eq!(lane, GF256_SCALAR_LANE);
    assert_eq!(product, naive);
}

#[test]
fn a_multi_word_configuration_declines_and_keeps_its_result() {
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let (product, naive, lane) = declined_case((9, 7, 5), Gf2mWide::<4, Gf2m256Cfg>::from_u64);

    drop(guard);

    assert_eq!(lane, GF256_SCALAR_LANE);
    assert_eq!(product, naive);
}

#[test]
fn a_single_word_configuration_of_another_degree_declines_and_keeps_its_result() {
    let guard = DISPATCH_LANE_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let (product, naive, lane) = declined_case((9, 7, 5), |v| {
        Gf2mWide::<1, Gf2m16Cfg>::from_u64(v & 0xffff)
    });

    drop(guard);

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
    let _guard = DISPATCH_LANE_MUTEX.lock().unwrap();
    let vector_backend = byte_gemm_strip() > 1;
    for poly in SWEEP_POLYNOMIALS {
        assert_eq!(
            element_field(poly)
                .element(1)
                .gemm_capability_for(32, 32, 16)
                .classical,
            vector_backend
        );
    }
    let smaller_field = Gf2mField::new(4, 0x13);
    with_gf256_classical_for_test(true, || {
        assert!(
            !smaller_field
                .element(1)
                .gemm_capability_for(32, 32, 16)
                .classical
        );
    });
    // The dynamic type alone cannot distinguish degree eight from other fields.
    assert!(!<Gf2mElement as FiniteField>::gemm_capability(0, 0, 0).classical);
    assert_eq!(
        <Gf2mWide<1, Gf256Poly11bCfg> as FiniteField>::gemm_capability(0, 0, 0).classical,
        vector_backend
    );
    assert_eq!(
        <Gf2mWide<1, Gf256Poly11dCfg> as FiniteField>::gemm_capability(0, 0, 0).classical,
        vector_backend
    );
}

/// Seven adjacent pairs on identical operands. Alternating the first arm
/// shares cache-order effects; setup and route assertions precede timing.
fn time_probe_pair<T>(
    cell: &str,
    output_cells: usize,
    routes: &[&str; 2],
    settings: [bool; 2],
    prepare: impl Fn() -> T,
    mut run: impl FnMut(usize, &mut T),
) {
    let mut samples = [Vec::new(), Vec::new()];
    for pair in 0..7 {
        for arm in [pair % 2, 1 - pair % 2] {
            with_gf256_classical_for_test(settings[arm], || {
                let mut inputs: [T; 3] = std::array::from_fn(|_| prepare());
                let start = std::time::Instant::now();
                for input in &mut inputs {
                    run(arm, input);
                }
                samples[arm].push(start.elapsed().as_secs_f64() * 1e9 / (3 * output_cells) as f64);
            });
        }
    }
    for (i, samples) in samples.iter().enumerate() {
        let summary = tuning_campaign_support::statistics::empirical_summary(samples).unwrap();
        println!(
            "{cell} arm={i} classical={} route={} ns_per_output_cell={:.3} iqr=[{:.3},{:.3}]",
            settings[i], routes[i], summary.median, summary.iqr_low, summary.iqr_high
        );
    }
}

fn check_probe_consumers<F: FiniteField>(
    n: usize,
    cols: usize,
    poly: u8,
    representation: &str,
    host: Option<&str>,
    matrix: impl Fn(usize, usize, &[u8]) -> FieldMatrix<F>,
) {
    // Start with a unit upper triangle, then add each completed row to the
    // next. Both triangular factors participate and the result is invertible.
    let mut left = seeded_bytes(0x9eed_0011, n * n);
    for i in 0..n {
        left[i * n..i * n + i].fill(0);
        left[i * n + i] = 1;
        if i > 0 {
            for j in 0..n {
                left[i * n + j] ^= left[(i - 1) * n + j];
            }
        }
    }
    let x = seeded_bytes(0x9eed_0012, n * cols);
    let product = schoolbook_gemm(&left, &x, (n, n, cols), poly);
    let a = matrix(n, n, &left);
    let x = matrix(n, cols, &x);
    let b = matrix(n, cols, &product);
    let (p, l, e, rank) = with_gf256_classical_for_test(false, || a.ple());
    assert_eq!(rank, n);
    let permuted_rhs = p.inverse().apply(&b);
    let active = tuning::active();
    let triangular = active.triangular();
    let force_blocked = gf2_core::tuning::TriangularSelectors::try_new(
        0,
        triangular.trsm_panel_rows(),
        triangular.base_case_max_dim(),
    )
    .unwrap();
    let mut ple_routes = ["no-byte-product"; 2];
    let mut fused_routes = ["per-cell"; 2];
    let mut solve_routes = ["recursive"; 2];
    for enabled in [false, true] {
        with_gf256_classical_for_test(enabled, || {
            let cap = a.get(0, 0).gemm_capability_for(n, n, cols);
            assert!(!cap.panels);
            assert_eq!(cap.lane_width, 1);
            assert_eq!(cap.classical, enabled);
            reset_last_gemm_axpy_dispatch_route();
            let mut out = x.clone();
            run_gemm_axpy_dispatch_for_test(&a, &x, &mut out);
            assert_eq!(out, b);
            let route = if enabled {
                gemm_axpy_route(n, n, cols)
            } else {
                GemmAxpyRoute::PerCell
            };
            assert_eq!(last_gemm_axpy_dispatch_route(), Some(route));
            if route == GemmAxpyRoute::WholeGemm {
                assert_eq!(last_gf256_table_lane(), GF256_TABLE_LANE);
                fused_routes[usize::from(enabled)] = "classical-byte-product";
            }
            take_last_gf256_gemm_route();
            let (arm_p, arm_l, arm_e, arm_rank) = a.ple();
            assert_eq!((&arm_p, &arm_l, &arm_e, arm_rank), (&p, &l, &e, rank));
            ple_routes[usize::from(enabled)] = match take_last_gf256_gemm_route() {
                Some(Gf256GemmRoute::Vector) => "vector-byte-product",
                Some(Gf256GemmRoute::Scalar) => "scalar-byte-product",
                Some(Gf256GemmRoute::PaddedVector) => "padded-byte-product",
                None => "no-byte-product",
            };
            if n == 96 {
                assert_eq!(
                    ple_routes[usize::from(enabled)] != "no-byte-product",
                    enabled
                );
            }
            reset_last_effective_trsm_panel_rows();
            assert_eq!(a.solve_batch(&b).as_ref(), Some(&x));
            let blocked = enabled
                && trsm_route(n) == TrsmRoute::Blocked
                && (representation != "Gf2mElement" || cols > 1);
            let panel = last_effective_trsm_panel_rows();
            assert_eq!(panel.is_some(), blocked);
            for observe in [true, false] {
                let mut rhs = permuted_rhs.clone();
                reset_last_effective_trsm_panel_rows();
                solve_prefactored_for_test(&l, &e, &mut rhs, triangular, observe);
                assert_eq!(rhs, x);
                assert_eq!(
                    last_effective_trsm_panel_rows(),
                    if observe { panel } else { None }
                );
            }
            if let Some(rows) = panel {
                solve_routes[usize::from(enabled)] = if n > rows {
                    "multi-panel"
                } else {
                    "single-panel-recursive"
                };
            }
            out = x.clone();
            run_gemm_axpy_quiet_for_test(&a, &x, &mut out);
            assert_eq!(out, b);
            assert_eq!(a.solve_batch_quiet_for_test(&b).as_ref(), Some(&x));
        });
    }
    let single_rhs = cols == 1 && trsm_route(n) == TrsmRoute::Blocked;
    if single_rhs {
        let mut rhs = permuted_rhs.clone();
        reset_last_effective_trsm_panel_rows();
        with_gf256_classical_for_test(true, || {
            solve_prefactored_for_test(&l, &e, &mut rhs, &force_blocked, true)
        });
        assert!(last_effective_trsm_panel_rows().is_some());
        assert_eq!(rhs, x);
    }
    if let Some(host) = host {
        let cell = format!(
            "host={host} field={representation} poly={:#05x} n={n} rhs={cols}",
            0x100 | u16::from(poly)
        );
        time_probe_pair(
            &format!("{cell} consumer=fused"),
            n * cols,
            &fused_routes,
            [false, true],
            || x.clone(),
            |_, out| {
                run_gemm_axpy_quiet_for_test(&a, &x, out);
                std::hint::black_box(out);
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=ple route_scope=byte_product"),
            n * n,
            &ple_routes,
            [false, true],
            || (),
            |_, _| {
                std::hint::black_box(a.ple_quiet_for_test());
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=solve_batch_including_ple route_scope=trsm"),
            n * cols,
            &solve_routes,
            [false, true],
            || (),
            |_, _| {
                std::hint::black_box(a.solve_batch_quiet_for_test(&b).unwrap());
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=prefactored_trsm"),
            n * cols,
            &solve_routes,
            [false, true],
            || permuted_rhs.clone(),
            |_, rhs| {
                solve_prefactored_for_test(&l, &e, rhs, triangular, false);
                std::hint::black_box(rhs);
            },
        );
        if single_rhs {
            time_probe_pair(
                &format!("{cell} consumer=prefactored_single_rhs_policy"),
                n,
                &[solve_routes[1], "forced-multi-panel"],
                [true, true],
                || permuted_rhs.clone(),
                |arm, rhs| {
                    let selectors = if arm == 0 { triangular } else { &force_blocked };
                    solve_prefactored_for_test(&l, &e, rhs, selectors, false);
                    std::hint::black_box(rhs);
                },
            );
        }
    }
}

#[test]
fn both_classical_probe_settings_match_the_schoolbook_product_and_known_solution() {
    let _guard = DISPATCH_LANE_MUTEX.lock().unwrap();
    let host = std::env::var("GF2_CLASSICAL_PROBE_HOST").ok();
    let active = gf2_core::tuning::active();
    let panel = active.triangular().trsm_panel_rows();
    assert_eq!(gemm_axpy_route(16, 16, 16), GemmAxpyRoute::WholeGemm);
    assert_eq!(trsm_route(96), TrsmRoute::Blocked);
    assert!(panel < 96);
    // At 96×1 the full-rank PLE's 48³ trailing product admits the
    // classical route. Only the prefactored lower/upper solves isolate TRSM.
    assert_eq!(gemm_axpy_route(48, 48, 48), GemmAxpyRoute::WholeGemm);
    assert_eq!(gemm_axpy_route(48, 48, 1), GemmAxpyRoute::PerCell);
    assert_eq!(
        gemm_axpy_route(96 - panel, panel, 1),
        GemmAxpyRoute::PerCell
    );
    if host.is_some() {
        let mode = if std::env::var("GF2_BENCH_WINDOW").as_deref() == Ok("1") {
            "window"
        } else {
            "indication"
        };
        println!(
            "mode={mode} byte_product_strip={} panel_rows={panel} trsm_min_dim={} fused_min_volume={} coefficient_panels=false matrix_witnesses=quiet gf256_lane_witness=thread_local",
            byte_gemm_strip(),
            active.triangular().trsm_blocked_min_dim(),
            active.gemm().axpy_fast_path_min_volume()
        );
    }
    for (n, cols) in [
        (12, 12),
        (16, 16),
        (32, 16),
        (64, 16),
        (96, 1),
        (96, 16),
        (128, 32),
    ] {
        for poly in SWEEP_POLYNOMIALS {
            let field = element_field(poly);
            check_probe_consumers(n, cols, poly, "Gf2mElement", host.as_deref(), |r, c, b| {
                element_matrix(&field, r, c, b)
            });
        }
        check_probe_consumers(
            n,
            cols,
            POLY_11B,
            "Gf2mWide",
            host.as_deref(),
            wide_matrix::<Gf256Poly11bCfg>,
        );
        check_probe_consumers(
            n,
            cols,
            POLY_11D,
            "Gf2mWide",
            host.as_deref(),
            wide_matrix::<Gf256Poly11dCfg>,
        );
    }
}

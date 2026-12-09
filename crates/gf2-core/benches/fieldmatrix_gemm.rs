//! Benchmarks `gemm` on square and skinny-output rectangular shapes over prime
//! and binary fields, with inputs derived from the shared bench seed.

use criterion::{black_box, criterion_group, BenchmarkId, Criterion, Throughput};
use gf2_core::alg::m4rm::multiply;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gf2m::{Gf2mByte, Gf2mWide, Gf2mWideConfig, Poly11b};
use gf2_core::matrix::BitMatrix;
use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, Gf251GemmRoute, PreparedEnvelope,
    ProfileId,
};

#[path = "common/seed.rs"]
mod seed;

use seed::{derive_seed, fp_matrix_from_seed, gf2m_wide_1_matrix_from_seed, MASTER_SEED};

const PRIME_P62: u64 = 4_611_686_018_427_387_847;
const PRIME_P48: u64 = 281_474_976_710_597;
const PRIME_P63: u64 = 9_223_372_036_854_775_783;

type Gf2m8 = Gf2mWide<1, Poly11b>;

/// GF(2^16) with the Conway polynomial `x^16 + x^5 + x^3 + x^2 + 1` (`@/citation/Lubeck2024`).
struct GemmGf2m16Cfg;
impl Gf2mWideConfig<1> for GemmGf2m16Cfg {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [0x002D];
    const NAME: &'static str = "GemmGf2m16Cfg";
}
type Gf2m16 = Gf2mWide<1, GemmGf2m16Cfg>;

// Order matters: a size's index is its `derive_seed` salt.
const SQUARE_SIZES: &[usize] = &[64, 256, 1024, 4096];

/// `(m, k, n)` shapes with a skinny output: `1024^0.5 = 32`, `1024^0.3 = 8`.
const RECT_SHAPES: &[(usize, usize, usize)] = &[(1024, 1024, 32), (1024, 1024, 8)];
const GF2M4_PRODUCT_SHAPES: &[(usize, usize, usize)] = &[
    RECT_SHAPES[0],
    RECT_SHAPES[1],
    (64, 64, 64),
    (256, 256, 256),
    (1024, 1024, 1024),
];

#[derive(Clone, Copy)]
struct ProductListing {
    square: bool,
    smoke: bool,
}

fn rect_seeds(index: usize) -> (u64, u64) {
    let size_idx = (SQUARE_SIZES.len() + index) as u64;
    (
        derive_seed(MASTER_SEED, "fgemm_rect", 0, size_idx, 0),
        derive_seed(MASTER_SEED, "fgemm_rect_b", 0, size_idx, 0),
    )
}

fn bench_square<F, FillFn>(
    c: &mut Criterion,
    group_name: &str,
    field_label: &str,
    sizes: &[usize],
    mut fill: FillFn,
) where
    F: gf2_core::field::FiniteField,
    FillFn: FnMut(usize, usize, u64) -> FieldMatrix<F>,
{
    let mut group = c.benchmark_group(group_name);
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(5));
    for (si, &n) in sizes.iter().enumerate() {
        group.throughput(Throughput::Elements(seed::ops_gemm(n, n, n) as u64));
        let seed_a = derive_seed(MASTER_SEED, "fgemm", 0, si as u64, 0);
        let seed_b = derive_seed(MASTER_SEED, "fgemm_b", 0, si as u64, 0);
        let mut operands = None;
        group.bench_with_input(BenchmarkId::new(field_label, n), &n, |bench, _| {
            let (a, b) = operands.get_or_insert_with(|| (fill(n, n, seed_a), fill(n, n, seed_b)));
            bench.iter(|| {
                let out = gemm(black_box(&*a), black_box(&*b));
                black_box(out);
            });
        });
    }
    group.finish();
}

fn bench_rect<F, FillFn>(
    c: &mut Criterion,
    group_name: &str,
    field_label: &str,
    shapes: &[(usize, usize, usize)],
    fill: FillFn,
) where
    F: gf2_core::field::FiniteField,
    FillFn: FnMut(usize, usize, u64) -> FieldMatrix<F>,
{
    bench_rect_product(c, group_name, field_label, shapes, fill, gemm);
}

fn bench_rect_product<M>(
    c: &mut Criterion,
    group_name: &str,
    field_label: &str,
    shapes: &[(usize, usize, usize)],
    mut fill: impl FnMut(usize, usize, u64) -> M,
    product: impl Fn(&M, &M) -> M,
) {
    let mut group = c.benchmark_group(group_name);
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(5));
    for (si, &(m, k, n)) in shapes.iter().enumerate() {
        group.throughput(Throughput::Elements(seed::ops_gemm(m, k, n) as u64));
        let (seed_a, seed_b) = rect_seeds(si);
        let mut operands = None;
        let id = BenchmarkId::new(field_label, format!("{m}x{k}x{n}"));
        group.bench_with_input(id, &(m, k, n), |bench, _| {
            let (a, b) = operands.get_or_insert_with(|| (fill(m, k, seed_a), fill(k, n, seed_b)));
            bench.iter(|| {
                let out = product(black_box(&*a), black_box(&*b));
                black_box(out);
            });
        });
    }
    group.finish();
}

fn install_gf251_benchmark_route() {
    let route = if std::env::var("GF2_GF251_ROUTE_A").as_deref() == Ok("1") {
        Gf251GemmRoute::F32Cascade
    } else if std::env::var("GF2_GF251_ROUTE_C").as_deref() == Ok("1") {
        Gf251GemmRoute::IntegerPanel
    } else {
        return;
    };
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_gf251_route(route);
    let id = ProfileId::parse("fieldmatrix-gemm").unwrap();
    let prepared =
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selectors))
            .unwrap()
            .build()
            .unwrap();
    tuning::install(prepared).unwrap();
}

fn bench_prime<const P: u64>(c: &mut Criterion, label: &str, rectangular: bool) {
    // A square's position is its seed index, including the appended M31 sizes.
    let sizes: &[usize] = match P {
        11 | 13 | 17 | 19 | 23 | 29 => &[256, 1024],
        257 | 8191 | 32749 | 4_294_967_291 | PRIME_P48 | PRIME_P62 | PRIME_P63 => &[64, 256, 1024],
        2_147_483_647 => &[64, 256, 1024, 4096, 16, 32, 128, 512, 2048],
        _ => SQUARE_SIZES,
    };
    bench_square(
        c,
        &format!("gemm/{label}"),
        label,
        sizes,
        fp_matrix_from_seed::<P>,
    );
    if rectangular {
        bench_rect(
            c,
            &format!("gemm_rect/{label}"),
            label,
            RECT_SHAPES,
            fp_matrix_from_seed::<P>,
        );
    }
}

fn bench_prime_grid(c: &mut Criterion) {
    macro_rules! comparison_primes {
        ($(($p:literal, $rust:literal, $label:literal, $salt:literal, $scope:literal)),* $(,)?) => {{
            $(bench_prime::<$p>(c, $rust, true);)*
            [$($p),*]
        }};
    }
    let compared = include!("../../../benchmarks/reference/comparison-primes.inc");
    // Preserve the Rust-only grid when a field joins the comparison.
    macro_rules! extra {
        ($(($p:expr, $label:literal, $rect:literal)),* $(,)?) => {
            $(if !compared.contains(&$p) { bench_prime::<{ $p }>(c, $label, $rect); })*
        };
    }
    extra!(
        (11, "Fp_11", false),
        (13, "Fp_13", false),
        (17, "Fp_17", false),
        (19, "Fp_19", false),
        (23, "Fp_23", false),
        (29, "Fp_29", false),
        (127, "Fp_127", false),
        (241, "Fp_241", false),
        (257, "Fp_257", false),
        (8191, "Fp_8191", false),
        (32749, "Fp_32749", false),
        (65537, "Fp_65537", true),
        (PRIME_P48, "Fp_p48", true),
        (PRIME_P62, "Fp_p62", true),
        (PRIME_P63, "Fp_p63", true),
    );
}

fn bench_gemm_gf2m8(c: &mut Criterion) {
    bench_square::<Gf2m8, _>(
        c,
        "gemm/Gf2m8",
        "Gf2m8",
        SQUARE_SIZES,
        gf2m_wide_1_matrix_from_seed::<Poly11b>,
    );
    bench_rect::<Gf2m8, _>(
        c,
        "gemm_rect/Gf2m8",
        "Gf2m8",
        RECT_SHAPES,
        gf2m_wide_1_matrix_from_seed::<Poly11b>,
    );
}

fn bench_gemm_gf2m16(c: &mut Criterion) {
    bench_square::<Gf2m16, _>(
        c,
        "gemm/Gf2m16",
        "Gf2m16",
        SQUARE_SIZES,
        gf2m_wide_1_matrix_from_seed::<GemmGf2m16Cfg>,
    );
    bench_rect::<Gf2m16, _>(
        c,
        "gemm_rect/Gf2m16",
        "Gf2m16",
        RECT_SHAPES,
        gf2m_wide_1_matrix_from_seed::<GemmGf2m16Cfg>,
    );
}

struct RectBinaryCfg<const DEGREE: usize, const LOW: u64>;

impl<const DEGREE: usize, const LOW: u64> Gf2mWideConfig<1> for RectBinaryCfg<DEGREE, LOW> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [LOW];
    const NAME: &'static str = "RectBinaryCfg";
}

type Conway8 = RectBinaryCfg<8, 0x1d>;
type Conway32 = RectBinaryCfg<32, 0x8299>;

fn splitmix_bits(rows: usize, cols: usize, mut seed: u64) -> BitMatrix {
    let mut matrix = BitMatrix::zeros(rows, cols);
    for row in 0..rows {
        for col in 0..cols {
            matrix.set(row, col, seed::splitmix64(&mut seed) & 1 != 0);
        }
    }
    matrix
}

fn small_binary_extensions(
    mut visit: impl FnMut(&str, fn(&mut Criterion, &str), fn(ProductListing)),
) {
    macro_rules! field {
        ($degree:literal, $low:literal, $label:literal) => {
            visit(
                $label,
                bench_byte_extension::<RectBinaryCfg<$degree, $low>>,
                emit_byte_extension::<RectBinaryCfg<$degree, $low>>,
            )
        };
    }
    field!(2, 0x3, "Gf2m2_0x7");
    field!(3, 0x3, "Gf2m3_0xb");
    field!(4, 0x3, "Gf2m4_0x13");
    field!(5, 0x5, "Gf2m5_0x25");
    field!(6, 0x3, "Gf2m6_0x43");
    field!(7, 0x3, "Gf2m7_0x83");
}

fn reference_extension_shapes<C: Gf2mWideConfig<1>>() -> &'static [(usize, usize, usize)] {
    if C::M == 4 {
        GF2M4_PRODUCT_SHAPES
    } else {
        RECT_SHAPES
    }
}

/// Fills the wide carrier's seeded matrix into `Gf2mByte`, the carrier for degrees 2 to 8.
fn gf2m_byte_matrix_from_seed<C: Gf2mWideConfig<1>>(
    rows: usize,
    cols: usize,
    seed: u64,
) -> FieldMatrix<Gf2mByte<C>> {
    let wide = gf2m_wide_1_matrix_from_seed::<C>(rows, cols, seed);
    let entries = (0..rows)
        .flat_map(|i| (0..cols).map(move |j| (i, j)))
        .map(|(i, j)| Gf2mByte::<C>::new(wide.get(i, j).words()[0] as u8))
        .collect();
    FieldMatrix::from_row_major(rows, cols, entries)
}

fn bench_byte_extension<C: Gf2mWideConfig<1>>(c: &mut Criterion, label: &str) {
    bench_rect(
        c,
        &format!("gemm_rect/{label}"),
        label,
        reference_extension_shapes::<C>(),
        gf2m_byte_matrix_from_seed::<C>,
    );
}

fn bench_reference_extension<C: Gf2mWideConfig<1>>(c: &mut Criterion, label: &str) {
    bench_rect(
        c,
        &format!("gemm_rect/{label}"),
        label,
        reference_extension_shapes::<C>(),
        gf2m_wide_1_matrix_from_seed::<C>,
    );
}

fn bench_gemm_reference_binary(c: &mut Criterion) {
    bench_rect_product(
        c,
        "gemm_rect/Gf2",
        "Gf2",
        RECT_SHAPES,
        splitmix_bits,
        multiply,
    );
    small_binary_extensions(|label, bench, _| bench(c, label));
    bench_byte_extension::<Conway8>(c, "Gf2m8_0x11d");
    bench_reference_extension::<Conway32>(c, "Gf2m32_0x100008299");
}

criterion_group! {
    name = gemm_benches;
    config = Criterion::default()
        .sample_size(10)
        .measurement_time(std::time::Duration::from_secs(5));
    targets =
        bench_prime_grid,
        bench_gemm_gf2m8,
        bench_gemm_gf2m16,
        bench_gemm_reference_binary
}
fn emit_products<M>(
    field: u64,
    shapes: &[(usize, usize, usize)],
    listing: ProductListing,
    fill: impl Fn(usize, usize, u64) -> M,
    product: impl Fn(&M, &M) -> M,
    residue: impl Fn(&M, usize, usize) -> u64,
) {
    for (index, &(m, k, n)) in shapes.iter().enumerate() {
        if (m == k && k == n) != listing.square {
            continue;
        }
        let (m, k, n) = if listing.smoke {
            (5, 65, n / 4)
        } else {
            (m, k, n)
        };
        let (seed_a, seed_b) = rect_seeds(index);
        print!("{field},{m},{k},{n},{seed_a},{seed_b}");
        if listing.smoke {
            let a = fill(m, k, seed_a);
            let b = fill(k, n, seed_b);
            let c = product(&a, &b);
            for (matrix, rows, cols) in [(&a, m, k), (&b, k, n), (&c, m, n)] {
                print!(",");
                for i in 0..rows {
                    for j in 0..cols {
                        let separator = if i == 0 && j == 0 { "" } else { " " };
                        print!("{separator}{}", residue(matrix, i, j));
                    }
                }
            }
        }
        println!();
    }
}

fn emit_prime<const P: u64>(listing: ProductListing) {
    emit_products(
        P,
        RECT_SHAPES,
        listing,
        fp_matrix_from_seed::<P>,
        gemm,
        |mat, i, j| mat.get(i, j).value(),
    );
}

fn emit_byte_extension<C: Gf2mWideConfig<1>>(listing: ProductListing) {
    let modulus = (1 << C::M) | C::MODULUS[0];
    assert_eq!(
        gf2_core::primitive_polys::PrimitivePolynomialDatabase::standard(C::M),
        Some(modulus)
    );
    emit_products(
        modulus,
        reference_extension_shapes::<C>(),
        listing,
        gf2m_byte_matrix_from_seed::<C>,
        gemm,
        |mat, i, j| u64::from(mat.get(i, j).value()),
    );
}

fn emit_extension<C: Gf2mWideConfig<1>>(listing: ProductListing) {
    let modulus = (1 << C::M) | C::MODULUS[0];
    assert_eq!(
        gf2_core::primitive_polys::PrimitivePolynomialDatabase::standard(C::M),
        Some(modulus)
    );
    emit_products(
        modulus,
        reference_extension_shapes::<C>(),
        listing,
        gf2m_wide_1_matrix_from_seed::<C>,
        gemm,
        |mat, i, j| mat.get(i, j).words()[0],
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some(mode @ ("--rect-list" | "--rect-smoke")) => {
            let listing = ProductListing {
                square: false,
                smoke: mode == "--rect-smoke",
            };
            macro_rules! comparison_primes {
                ($(($p:literal, $rust:literal, $label:literal, $salt:literal, $scope:literal)),* $(,)?) => {{
                    $(emit_prime::<$p>(listing);)*
                }};
            }
            include!("../../../benchmarks/reference/comparison-primes.inc");
        }
        Some(mode @ ("--rect-binary-list" | "--rect-binary-smoke")) => {
            let listing = ProductListing {
                square: args.next().as_deref() == Some("square"),
                smoke: mode == "--rect-binary-smoke",
            };
            emit_products(
                2,
                RECT_SHAPES,
                listing,
                splitmix_bits,
                multiply,
                |mat, i, j| u64::from(mat.get(i, j)),
            );
            small_binary_extensions(|_, _, emit| emit(listing));
            emit_byte_extension::<Conway8>(listing);
            emit_extension::<GemmGf2m16Cfg>(listing);
            emit_extension::<Conway32>(listing);
        }
        _ => {
            install_gf251_benchmark_route();
            gemm_benches();
            Criterion::default().configure_from_args().final_summary();
        }
    }
}

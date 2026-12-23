//! Benchmarks `gemm` on square and skinny-output rectangular shapes over prime
//! and binary fields, with inputs derived from the shared bench seed.

#[path = "common/d37.rs"]
mod d37;

use std::process::ExitCode;

use criterion::{black_box, criterion_group, BenchmarkId, Criterion, Throughput};
use gf2_core::alg::m4rm::multiply;
use gf2_core::compute::ComputeBackend;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gf2m::{Gf2mByte, Gf2mWide, Gf2mWideConfig, Poly11b};
use gf2_core::matrix::BitMatrix;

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
/// GF(2) product shapes: the skinny-output rectangles, then squares across
/// the M4RM table-width and cache regimes.
const BIT_GUARD_SHAPES: &[(usize, usize, usize)] = &[
    RECT_SHAPES[0],
    RECT_SHAPES[1],
    (64, 64, 64),
    (256, 256, 256),
    (1024, 1024, 1024),
    (2048, 2048, 2048),
    (4096, 4096, 4096),
];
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

struct Guard<'a> {
    request: d37::Request,
    selector: Option<&'a str>,
    status: Option<ExitCode>,
}

enum Runner<'a> {
    Criterion(&'a mut Criterion),
    Guard(Guard<'a>),
}

enum Carrier {
    Prime,
    Byte,
    Wide,
    Bit,
}

impl Carrier {
    fn name(&self, label: &str) -> String {
        match self {
            Self::Prime => label.to_owned(),
            Self::Byte => format!("Gf2mByte {label}"),
            Self::Wide => format!("Gf2mWide {label}"),
            Self::Bit => "BitMatrix".to_owned(),
        }
    }
}

type Product = (String, (usize, usize, usize), (u64, u64));

fn bench_products<M>(
    runner: &mut Runner<'_>,
    group_name: &str,
    field_label: &str,
    carrier: Carrier,
    shapes: impl Iterator<Item = Product>,
    mut fill: impl FnMut(usize, usize, u64) -> M,
    product: impl Fn(&M, &M) -> M,
) {
    let (mut group, mut guard) = match runner {
        Runner::Criterion(c) => {
            let mut group = c.benchmark_group(group_name);
            group.sample_size(10);
            group.measurement_time(std::time::Duration::from_secs(5));
            (Some(group), None)
        }
        Runner::Guard(guard) => (None, Some(guard)),
    };
    for (size, (m, k, n), (seed_a, seed_b)) in shapes {
        let mut setup = || (fill(m, k, seed_a), fill(k, n, seed_b));
        if let Some(guard) = &mut guard {
            let id = format!("^{group_name}/{field_label}/{size}$");
            if guard.selector.is_some_and(|s| s != id) {
                continue;
            }
            if guard.selector.is_some() && guard.status.is_some() {
                guard.status = Some(ExitCode::from(2));
                return;
            }
            let inputs = serde_json::json!({
                "selector": id, "carrier": carrier.name(field_label), "shape": [m, k, n],
                "seed_a": seed_a, "seed_b": seed_b,
            });
            guard.status = Some(
                guard
                    .request
                    .run(inputs, setup, |(a, b)| d37::timed(|| Some(product(a, b)))),
            );
        } else if let Some(group) = &mut group {
            group.throughput(Throughput::Elements(seed::ops_gemm(m, k, n) as u64));
            let mut operands = None;
            let id = BenchmarkId::new(field_label, size);
            group.bench_with_input(id, &(m, k, n), |bench, _| {
                let (a, b) = operands.get_or_insert_with(&mut setup);
                bench.iter(|| {
                    let out = product(black_box(&*a), black_box(&*b));
                    black_box(out);
                });
            });
        }
    }
    if let Some(group) = group {
        group.finish();
    }
}

fn bench_square<F, FillFn>(
    c: &mut Runner<'_>,
    field_label: &str,
    carrier: Carrier,
    sizes: &[usize],
    fill: FillFn,
) where
    F: gf2_core::field::FiniteField,
    FillFn: FnMut(usize, usize, u64) -> FieldMatrix<F>,
{
    let shapes = sizes.iter().enumerate().map(|(i, &n)| {
        let a = derive_seed(MASTER_SEED, "fgemm", 0, i as u64, 0);
        let b = derive_seed(MASTER_SEED, "fgemm_b", 0, i as u64, 0);
        (n.to_string(), (n, n, n), (a, b))
    });
    bench_products(
        c,
        &format!("gemm/{field_label}"),
        field_label,
        carrier,
        shapes,
        fill,
        gemm,
    );
}

fn bench_rect_product<M>(
    c: &mut Runner<'_>,
    field_label: &str,
    carrier: Carrier,
    shapes: &[(usize, usize, usize)],
    fill: impl FnMut(usize, usize, u64) -> M,
    product: impl Fn(&M, &M) -> M,
) {
    let shapes = shapes
        .iter()
        .enumerate()
        .map(|(i, &(m, k, n))| (format!("{m}x{k}x{n}"), (m, k, n), rect_seeds(i)));
    bench_products(
        c,
        &format!("gemm_rect/{field_label}"),
        field_label,
        carrier,
        shapes,
        fill,
        product,
    );
}

fn bench_prime<const P: u64>(c: &mut Runner<'_>, label: &str, rectangular: bool) {
    // A square's position is its seed index, including the appended M31 sizes.
    let sizes: &[usize] = match P {
        11 | 13 | 17 | 19 | 23 | 29 => &[256, 1024],
        257 | 8191 | 32749 | 4_294_967_291 | PRIME_P48 | PRIME_P62 | PRIME_P63 => &[64, 256, 1024],
        2_147_483_647 => &[64, 256, 1024, 4096, 16, 32, 128, 512, 2048],
        _ => SQUARE_SIZES,
    };
    bench_square(c, label, Carrier::Prime, sizes, fp_matrix_from_seed::<P>);
    if rectangular {
        bench_rect_product(
            c,
            label,
            Carrier::Prime,
            RECT_SHAPES,
            fp_matrix_from_seed::<P>,
            gemm,
        );
    }
}

fn bench_prime_grid(c: &mut Runner<'_>) {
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

fn bench_gemm_gf2m8(c: &mut Runner<'_>) {
    bench_square::<Gf2m8, _>(
        c,
        "Gf2m8",
        Carrier::Wide,
        SQUARE_SIZES,
        gf2m_wide_1_matrix_from_seed::<Poly11b>,
    );
    bench_rect_product(
        c,
        "Gf2m8",
        Carrier::Wide,
        RECT_SHAPES,
        gf2m_wide_1_matrix_from_seed::<Poly11b>,
        gemm,
    );
}

fn bench_gemm_gf2m16(c: &mut Runner<'_>) {
    bench_square::<Gf2m16, _>(
        c,
        "Gf2m16",
        Carrier::Wide,
        SQUARE_SIZES,
        gf2m_wide_1_matrix_from_seed::<GemmGf2m16Cfg>,
    );
    bench_rect_product(
        c,
        "Gf2m16",
        Carrier::Wide,
        RECT_SHAPES,
        gf2m_wide_1_matrix_from_seed::<GemmGf2m16Cfg>,
        gemm,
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
    mut visit: impl FnMut(&str, fn(&mut Runner<'_>, &str), fn(ProductListing)),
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

fn bench_byte_extension<C: Gf2mWideConfig<1>>(c: &mut Runner<'_>, label: &str) {
    bench_rect_product(
        c,
        label,
        Carrier::Byte,
        reference_extension_shapes::<C>(),
        gf2m_byte_matrix_from_seed::<C>,
        gemm,
    );
}

fn bench_reference_extension<C: Gf2mWideConfig<1>>(c: &mut Runner<'_>, label: &str) {
    bench_rect_product(
        c,
        label,
        Carrier::Wide,
        reference_extension_shapes::<C>(),
        gf2m_wide_1_matrix_from_seed::<C>,
        gemm,
    );
}

fn bench_gemm_reference_binary(c: &mut Runner<'_>) {
    bench_rect_product(
        c,
        "Gf2",
        Carrier::Bit,
        BIT_GUARD_SHAPES,
        splitmix_bits,
        multiply,
    );
    small_binary_extensions(|label, bench, _| bench(c, label));
    bench_byte_extension::<Conway8>(c, "Gf2m8_0x11d");
    bench_reference_extension::<Conway32>(c, "Gf2m32_0x100008299");
}

fn register(runner: &mut Runner<'_>) {
    bench_prime_grid(runner);
    bench_gemm_gf2m8(runner);
    bench_gemm_gf2m16(runner);
    bench_gemm_reference_binary(runner);
}

fn criterion_grid(c: &mut Criterion) {
    register(&mut Runner::Criterion(c));
}

criterion_group! {
    name = gemm_benches;
    config = Criterion::default()
        .sample_size(10)
        .measurement_time(std::time::Duration::from_secs(5));
    targets = criterion_grid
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

/// Scheduler run time of each thread of this process, keyed by thread ID.
///
/// The kernel brings a thread's schedstat up to date when it blocks, so the
/// caller first sleeps until spinning pool workers and itself have blocked.
fn thread_times() -> std::io::Result<Vec<(u64, u64)>> {
    std::thread::sleep(SETTLE);
    let mut times = Vec::new();
    for task in std::fs::read_dir("/proc/self/task")? {
        let task = task?;
        // A thread that exited since the listing has no schedstat.
        let Ok(stat) = std::fs::read_to_string(task.path().join("schedstat")) else {
            continue;
        };
        let parse = |text: Option<&str>| text.and_then(|value| value.parse().ok());
        let invalid = || std::io::Error::other("malformed task entry");
        let tid = parse(task.file_name().to_str()).ok_or_else(invalid)?;
        let ns = parse(stat.split_whitespace().next()).ok_or_else(invalid)?;
        times.push((tid, ns));
    }
    Ok(times)
}

/// The global Rayon pool size; the first call starts the pool.
fn pool_size() -> usize {
    #[cfg(feature = "parallel")]
    return rayon::current_num_threads();
    #[cfg(not(feature = "parallel"))]
    return 1;
}

/// Clears the row-strip observation, which `test-support` builds record.
fn reset_row_strips() {
    #[cfg(feature = "test-support")]
    gf2_core::alg::m4rm::reset_m4rm_effective_schedule_observation();
}

/// The ` strips=N` field of the thread line. Without `test-support` it is
/// empty, and `square-m4ri.py` refuses the line.
fn row_strips_field() -> std::io::Result<String> {
    #[cfg(feature = "test-support")]
    return gf2_core::alg::m4rm::m4rm_row_strips_observation()
        .map(|strips| format!(" strips={strips}"))
        .ok_or_else(|| std::io::Error::other("no M4RM product was observed"));
    #[cfg(not(feature = "test-support"))]
    Ok(String::new())
}

/// Prints the number of threads, the caller included, whose run time advanced
/// since `before`, as the M4RI driver reports it, with the Rayon pool size,
/// whether the `parallel` feature is built and, with `test-support`, the row
/// strips the last product since [`reset_row_strips`] ran on.
fn report_threads(before: &[(u64, u64)]) -> std::io::Result<()> {
    let strips = row_strips_field()?;
    let ran = thread_times()?
        .into_iter()
        .filter(|&(tid, ns)| {
            let start = before
                .iter()
                .find(|&&(id, _)| id == tid)
                .map_or(0, |&(_, ns)| ns);
            ns > start
        })
        .count();
    let parallel = u8::from(cfg!(feature = "parallel"));
    println!(
        "threads active={ran} pool={} parallel={parallel}{strips}",
        pool_size()
    );
    Ok(())
}

/// Row-major hash of the matrix bits in 64-column words, as `matrix_digest` in
/// `m4ri_bench.c` computes it.
fn digest(matrix: &BitMatrix) -> u64 {
    let mut h: u64 = 0x6a09_e667_f3bc_c909;
    for row in 0..matrix.rows() {
        for &word in matrix.row_words(row) {
            h = (h ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h ^= h >> 32;
        }
    }
    h
}

/// Outlasts the spin of idle Rayon and OpenMP workers before they block.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

// Match the M4RI owned-result timer, including allocation and destruction of the output.
// `operator` is the `&a * &b` product, `cpu-backend` the `CpuBackend` matmul.
// `square-m4ri.py` records that the products are called from the main thread.
fn bit_square(args: &[String]) -> Option<ExitCode> {
    let [route, order, seed_a, seed_b, mode] = args else {
        return None;
    };
    let n: usize = order.parse().ok()?;
    let seed_a = seed_a.parse().ok()?;
    let seed_b = seed_b.parse().ok()?;
    let a = splitmix_bits(n, n, seed_a);
    let b = splitmix_bits(n, n, seed_b);
    let backend = match route.as_str() {
        "operator" => None,
        "cpu-backend" => Some(gf2_core::compute::CpuBackend::new()),
        _ => return None,
    };
    let product = || match &backend {
        None => black_box(&a) * black_box(&b),
        Some(backend) => backend.matmul(black_box(&a), black_box(&b)),
    };
    let threads = match mode.as_str() {
        "smoke" => {
            for matrix in [&a, &b, &product()] {
                for i in 0..n {
                    for j in 0..n {
                        let separator = if i == 0 && j == 0 { "" } else { " " };
                        print!("{separator}{}", u8::from(matrix.get(i, j)));
                    }
                }
                println!();
            }
            return Some(ExitCode::SUCCESS);
        }
        "digest" => {
            // The pool's start is not part of the product.
            pool_size();
            let before = thread_times();
            reset_row_strips();
            let c = product();
            println!(
                "digest {:016x} {:016x} {:016x}",
                digest(&a),
                digest(&b),
                digest(&c)
            );
            before
        }
        calls => {
            let calls = calls.parse::<std::num::NonZeroU32>().ok()?.get();
            // The pool's start is not part of the product.
            pool_size();
            drop(black_box(product()));
            let before = thread_times();
            reset_row_strips();
            let mut elapsed = std::time::Duration::ZERO;
            for _ in 0..calls {
                let start = std::time::Instant::now();
                drop(black_box(product()));
                elapsed += start.elapsed();
            }
            let ns = elapsed.as_nanos() / u128::from(calls);
            let throughput = 2.0 * (n as f64).powi(3) / (ns as f64 * 1e-9);
            println!(
                "gf2,matmul,GF(2),{n},{n},{n},uniform_rect_owned,{seed_a},{ns},{throughput:e}"
            );
            before
        }
    };
    match threads.and_then(|before| report_threads(&before)) {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("cannot report the threads and row strips of the product: {error}");
            Some(ExitCode::FAILURE)
        }
    }
}

fn main() -> ExitCode {
    d37::run_witness(run)
}

fn run(args: Vec<String>) -> ExitCode {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("--bit-square") => {
            return bit_square(&args.collect::<Vec<_>>()).unwrap_or(ExitCode::from(2));
        }
        Some("--d37") => {
            let Some(request) = args.next().and_then(|n| d37::Request::parse(&n)) else {
                return ExitCode::from(2);
            };
            let args = args.collect::<Vec<_>>();
            let selector = match args.as_slice() {
                [flag, id] if flag == "--test" => Some(id.as_str()),
                [flag] if flag == "--list" && matches!(request, d37::Request::Describe) => None,
                _ => return ExitCode::from(2),
            };
            let mut guard = Runner::Guard(Guard {
                request,
                selector,
                status: None,
            });
            register(&mut guard);
            let Runner::Guard(Guard { status, .. }) = guard else {
                unreachable!()
            };
            return status.unwrap_or(ExitCode::from(2));
        }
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
            gemm_benches();
            Criterion::default().configure_from_args().final_summary();
        }
    }
    ExitCode::SUCCESS
}

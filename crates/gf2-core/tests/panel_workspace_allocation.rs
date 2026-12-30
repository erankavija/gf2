//! Heap requests on repeated panel products and elimination calls.
use gf2_core::field::matrix::{gemm, gemm_with_panel_threshold, FieldMatrix, UnitDiag};
use gf2_core::field::panel_gemm::{
    panel_gemm, prime_gemm_scratch_bytes, release_thread_scratch, retained_thread_scratch_bytes,
    PanelAlgorithm, PanelCarrier, PanelThreshold, PanelWorkspace,
};
use gf2_core::field::resources::{Ordinary, Prepare, Prohibit, ResourceMarker, ResourcePolicy};
use gf2_core::field::{ConstField, FieldIdentity, FieldPoly, FiniteField};
use gf2_core::gf2m::{take_last_gf256_gemm_route, Gf256, Gf2mElement, Gf2mField, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, QuotientElement, QuotientField};
use gf2_core::reference::Routes;
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};
use thread_allocations::{count, count_process, CountingAllocator, Counts};

#[path = "support/carrier_families.rs"]
mod carriers;
#[path = "support/core_tuning.rs"]
mod support;
#[path = "support/tower_fields.rs"]
mod tower_fields;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn per_cell_view_allocates_only_the_transpose() {
    use gf2_core::field::matrix::gemm_into_view_with_panel_threshold;
    type F = Fp<{ (1u64 << 61) - 1 }>;
    let (m, k, n) = (19, 31, 37);
    let a = FieldMatrix::new(m, k + 1, F::one());
    let b = FieldMatrix::new(k, n + 1, F::one());
    let mut c = FieldMatrix::zeros(m, n + 1);
    let mut product = || {
        gemm_into_view_with_panel_threshold(
            &a.submat(.., 1..),
            &b.submat(.., 1..),
            c.submat_mut(.., 1..),
            PanelThreshold::Structural,
        )
    };
    product();
    let (_, requests) = count(product);
    assert_eq!(
        (requests.allocations, requests.bytes),
        (1, (k * n * size_of::<F>()) as u64)
    );
    assert_eq!(c.get(m - 1, n), F::new(k as u64));
}

#[test]
fn warm_byte_lane_product_reuses_packed_storage() {
    type F = Fp<7>;
    // A MiB-scale packed right operand, with both dot and output fringes.
    let (m, k, n) = (3, 1025, 1023);
    let a = FieldMatrix::new(m, k, F::one());
    let b = FieldMatrix::new(k, n, F::one());
    install_bound(usize::MAX);
    on_serial_worker(|| {
        gemm(&a, &b);
        let (product, requests) = count(|| gemm(&a, &b));
        // The returned matrix is the only request of a warm product.
        assert_eq!(
            (requests.allocations, requests.bytes),
            (1, (m * n * size_of::<F>()) as u64),
            "warm byte-lane product: {requests:?}"
        );
        for i in 0..m {
            assert!(product.row(i).iter().all(|&x| x == F::new(k as u64)));
        }
    });
}

#[test]
fn integer_panel_belongs_to_its_loan_or_the_prime_store() {
    use gf2_core::field::panel_gemm::with_prime_gemm_scratch_borrowed;
    #[cfg(not(feature = "simd"))]
    use gf2_core::reference::BytePrimeKernel;

    fn check<const P: u64>(choice: Routes) {
        release_thread_scratch();
        let (mut first, mut second) = (Default::default(), Default::default());
        let mut kept = 0;
        let shapes = [(8, 9, 7), (1, 65, 3), (3, 1, 5), (1, 65, 3)];
        for (index, (m, k, n)) in shapes.into_iter().enumerate() {
            let entries = |len, salt| {
                (0..len)
                    .map(|i| Fp::<P>::new(P - 1 - (i as u64 * 5 + salt) % P))
                    .collect::<Vec<_>>()
            };
            let (a, b) = (entries(m * k, 1), entries(n * k, 3));
            let expected: Vec<_> = (0..m * n)
                .map(|at| {
                    let sum = (0..k).fold(0u128, |sum, t| {
                        let x = a[at / n * k + t].value() as u128;
                        let y = b[at % n * k + t].value() as u128;
                        (sum + x * y) % P as u128
                    });
                    Fp::<P>::new(sum as u64)
                })
                .collect();
            let mut out = vec![Fp::<P>::zero(); m * n];
            macro_rules! product {
                ($loan:expr) => {{
                    out.fill(Fp::<P>::one());
                    let (ran, counts) = count(|| {
                        Fp::<P>::try_simd_gemm_classical(choice, &a, &b, m, k, n, &mut out, $loan)
                    });
                    assert!(ran);
                    assert_eq!(out, expected);
                    counts
                }};
            }
            for part in [&mut first, &mut second] {
                let first = product!(Some(&mut *part));
                if index + 1 == shapes.len() {
                    // The small product before it released the larger panel.
                    assert!(first.bytes > 0);
                }
                assert!(product!(Some(part)).is_zero());
            }
            // A held part leaves the thread's store alone.
            assert_eq!(prime_gemm_scratch_bytes(), kept, "prime {P}, {m}x{k}x{n}");
            let direct = Fp::<P>::with_gemm_scratch(|part| product!(part));
            assert!(prime_gemm_scratch_bytes() >= kept.max(k * n.min(4) * size_of::<u64>()));
            kept = prime_gemm_scratch_bytes();
            if index + 1 == shapes.len() {
                assert!(direct.is_zero(), "the store keeps its largest panel");
            }
            assert!(Fp::<P>::with_gemm_scratch(|part| product!(part)).is_zero());
            let nested = with_prime_gemm_scratch_borrowed(|| {
                Fp::<P>::with_gemm_scratch(|part| product!(part))
            });
            for counts in [nested, product!(None)] {
                assert!(counts.allocations > 0);
                assert_eq!(counts.allocations, counts.deallocations);
            }
        }
        release_thread_scratch();
        assert_eq!(prime_gemm_scratch_bytes(), 0);
    }

    on_serial_worker(|| {
        check::<4_611_686_018_427_387_847>(Routes::AUTOMATIC);
        #[cfg(not(feature = "simd"))]
        check::<7>(
            Routes::AUTOMATIC.with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock),
        );
    });
}

#[test]
fn classical_gemm_pack_belongs_to_each_loan() {
    classical_loans(Routes::AUTOMATIC);
}
fn classical_loans(routes: Routes) {
    fn check<F: ConstField>(routes: Routes, lent: bool) {
        release_thread_scratch();
        let n = 64;
        let a = vec![F::one(); n * n];
        let b_t = a.clone();
        let mut out = vec![F::zero(); n * n];
        let (mut first, mut second) = (Default::default(), Default::default());
        let field = std::any::type_name::<F>();
        let dot = (0..n).fold(F::zero(), |sum, _| sum + F::one());
        macro_rules! product {
            ($loan:expr) => {{
                out.fill(F::zero());
                let (ran, requests) = count(|| {
                    F::try_simd_gemm_classical(routes, &a, &b_t, n, n, n, &mut out, $loan)
                });
                assert_eq!(ran, lent, "classical route over {field}");
                assert!(
                    !ran || out.iter().all(|x| *x == dot),
                    "product over {field}"
                );
                requests
            }};
        }
        let first_cold = product!(Some(&mut first));
        let second_cold = product!(Some(&mut second));
        let first_warm = product!(Some(&mut first));
        let second_warm = product!(Some(&mut second));
        let lone = product!(None);
        if !lent {
            // A declining hook keeps nothing in the part.
            for requests in [first_cold, second_cold, first_warm, second_warm, lone] {
                assert_eq!(
                    requests.allocations, requests.deallocations,
                    "declined over {field}: {requests:?}"
                );
            }
            return;
        }
        assert!(
            first_cold.allocations > 0 && second_cold.allocations > 0,
            "independent first packs over {field}: {first_cold:?}, {second_cold:?}"
        );
        assert!(
            first_warm.is_zero() && second_warm.is_zero(),
            "warm packs over {field}: {first_warm:?}, {second_warm:?}"
        );
        assert!(lone.allocations > 0, "lone product: {lone:?}");
        assert_eq!(
            lone.allocations, lone.deallocations,
            "lone product: {lone:?}"
        );
    }

    on_serial_worker(|| {
        check::<Fp<7>>(routes, true);
        check::<Fp<251>>(routes, true);
        check::<Fp<65521>>(routes, true);
        check::<Fp<2_147_483_647>>(routes, m31_lent_route(64));
        check::<Gf256<Poly11d>>(routes, true);
        check::<gf2_core::gf2m::Gf2mWide<1, Poly11d>>(routes, true);
    });
}

/// Whether Mersenne31 uses its packed whole-product kernel.
fn m31_lent_route(n: usize) -> bool {
    #[cfg(feature = "simd")]
    {
        use gf2_core::gfp::simd_ops::PrimeGemmRoute;
        use gf2_core::reference::{self, Routes};
        matches!(
            reference::prime_gemm_route::<Fp<2_147_483_647>>(Routes::AUTOMATIC, n, n, n),
            PrimeGemmRoute::Mersenne31RowMajor | PrimeGemmRoute::Mersenne31Dot
        )
    }
    #[cfg(not(feature = "simd"))]
    {
        let _ = n;
        false
    }
}

fn warm_public_panel_product() {
    type F = ConstQuotient<3, Gf251Cubic>;
    install_bound(usize::MAX);
    on_serial_worker(|| {
        let n = 64;
        let a = FieldMatrix::<F>::identity(n);
        let mut out = FieldMatrix::new(n, n, F::zero());
        let mut workspace = PanelWorkspace::new();
        workspace.set_algorithm(Some(PanelAlgorithm::EvaluationInterpolation));
        let mut product = || {
            panel_gemm(
                &F::one(),
                &a,
                &a,
                &F::zero(),
                &mut out.submat_mut(.., ..),
                &mut workspace,
            );
        };
        release_thread_scratch();
        product();
        let (_, requests) = count(product);
        assert!(requests.is_zero(), "warm public panel_gemm: {requests:?}");
        assert_eq!(out, a);
    });
}

/// Requests of `out ← a · a` through `workspace`.
fn held_product<F: PanelCarrier + ConstField>(
    a: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
    workspace: &mut PanelWorkspace<F::Base>,
) -> Counts {
    let mut out = out.submat_mut(.., ..);
    count(|| panel_gemm(&F::one(), a, a, &F::zero(), &mut out, workspace)).1
}

/// A held workspace owns every buffer of a serial product: releasing the
/// thread's scratch and moving the workspace to another thread cost no request
/// beyond `metadata` bytes of row-block slices, freed within the call.
fn held_workspace_owns_its_packing<F: PanelCarrier + ConstField>(
    entry: impl Fn(u64) -> F,
    algorithm: PanelAlgorithm,
    metadata: usize,
) {
    let field = std::any::type_name::<F>();
    let reuses = |requests: Counts| {
        requests.reallocations == 0
            && requests.allocations == requests.deallocations
            && requests.bytes <= metadata as u64
    };
    let matrix = |n: usize| {
        let mut a = FieldMatrix::new(n, n, F::zero());
        for i in 0..n {
            for j in 0..n {
                a.set(i, j, entry((i * 31 + j * 7 + i * j) as u64));
            }
        }
        a
    };
    let a = matrix(64);
    let expected = gemm_with_panel_threshold(&a, &a, PanelThreshold::Generic);
    let mut out = FieldMatrix::zeros(64, 64);
    let mut workspace = PanelWorkspace::new();
    workspace.set_algorithm(Some(algorithm));
    release_thread_scratch();
    let cold = held_product(&a, &mut out, &mut workspace);
    assert!(cold.allocations > 0, "cold product over {field}: {cold:?}");
    // The second product returns the first one's coefficients to the free
    // list, whose vector of descriptors then has its final length.
    held_product(&a, &mut out, &mut workspace);
    release_thread_scratch();
    let warm = held_product(&a, &mut out, &mut workspace);
    assert!(reuses(warm), "after release over {field}: {warm:?}");
    assert_eq!(out, expected, "{field}");
    // The workspace leaves nothing on the thread.
    assert_eq!(retained_thread_scratch_bytes(), 0, "{field}");
    assert_eq!(prime_gemm_scratch_bytes(), 0, "{field}");

    std::thread::scope(|scope| {
        let moved = scope.spawn(|| {
            on_serial_worker(|| {
                let requests = held_product(&a, &mut out, &mut workspace);
                assert_eq!(out, expected, "{field}");
                requests
            })
        });
        let moved = moved.join().unwrap();
        assert!(reuses(moved), "after migration over {field}: {moved:?}");
    });

    for n in [63, 65, 1, 64] {
        let a = matrix(n);
        let expected = gemm_with_panel_threshold(&a, &a, PanelThreshold::Generic);
        let mut out = FieldMatrix::zeros(n, n);
        release_thread_scratch();
        held_product(&a, &mut out, &mut workspace);
        assert_eq!(out, expected, "order {n} over {field}");
        let warm = held_product(&a, &mut out, &mut workspace);
        assert!(reuses(warm), "order {n} over {field}: {warm:?}");
        assert_eq!(out, expected, "order {n} over {field}");
    }
}

fn held_workspace_cells() {
    // The conformance results come from the generic route, whose own scratch
    // the bound of zero keeps off the thread.
    install_bound(0);
    let fp7 = |x: u64| Fp::<7>::new(x % 7);
    let small = move |x: u64| tower_fields::Fq2Small::new(fp7(x), fp7(x >> 3));
    let nested = move |x: u64| tower_fields::Fq6Small::new(small(x), small(x + 5), small(x + 9));
    on_serial_worker(|| {
        held_workspace_owns_its_packing(small, PanelAlgorithm::Karatsuba, 0);
        held_workspace_owns_its_packing(nested, PanelAlgorithm::Karatsuba, 0);
        let gf343 = carriers::const_quotient::<3, carriers::Gf343>(fp7);
        held_workspace_owns_its_packing(&gf343, PanelAlgorithm::Karatsuba, 0);
        held_workspace_owns_its_packing(
            &gf343,
            PanelAlgorithm::EvaluationInterpolation,
            compact_block_metadata::<3, Fp<7>>(),
        );
        let m31 = |x: u64| Fp::<2_147_483_647>::new(x.wrapping_mul(0x9e37_79b9) % 2_147_483_647);
        let quadratic = move |x: u64| QuadraticM31::new([m31(x), m31(x + 3)]);
        if m31_lent_route(64) {
            held_workspace_owns_its_packing(quadratic, PanelAlgorithm::Karatsuba, 0);
        }
    });
}

struct M31Quadratic;
impl ConstQuotientConfig<2> for M31Quadratic {
    type BaseField = Fp<2_147_483_647>;
    const MODULUS: [Fp<2_147_483_647>; 2] = [Fp::new(1), Fp::new(0)];
}
type QuadraticM31 = ConstQuotient<2, M31Quadratic>;

/// Bytes the calling thread keeps for panel products and base packing.
fn kept_bytes() -> usize {
    retained_thread_scratch_bytes() + prime_gemm_scratch_bytes()
}

/// Runs `test` in pools of one and four workers under the default selectors
/// with the given retention setting, or once without a pool.
fn on_pools(retention: Option<usize>, test: impl Fn() + Sync) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors
        .gemm
        .with_panel_workspace_retention_bytes(retention);
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    #[cfg(feature = "parallel")]
    for workers in [1, 4] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap();
        pool.install(&test);
    }
    #[cfg(not(feature = "parallel"))]
    test();
}

/// `f` on every thread of the current pool.
fn on_every_thread<R: Send>(f: impl Fn() -> R + Sync) -> Vec<R> {
    #[cfg(feature = "parallel")]
    return rayon::broadcast(|_| f());
    #[cfg(not(feature = "parallel"))]
    vec![f()]
}

/// Bytes of the panel workspaces over `B` in the idle lists of the pool. Leaves
/// an empty one on threads without.
fn idle_panel_bytes<B: FiniteField>() -> usize {
    let on_thread = || {
        let idle = retained_thread_scratch_bytes();
        B::with_panel_workspace(|_| idle - retained_thread_scratch_bytes())
    };
    on_every_thread(on_thread).iter().sum()
}

fn release_every_thread() {
    on_every_thread(release_thread_scratch);
    assert!(on_every_thread(kept_bytes).iter().all(|&bytes| bytes == 0));
}

fn filled<F: ConstField>(m: usize, n: usize, entry: &impl Fn(u64) -> F) -> FieldMatrix<F> {
    let cells: Vec<_> = (0..m * n).map(|i| entry((i * i + 31 * i) as u64)).collect();
    FieldMatrix::from_row_major(m, n, cells.into())
}

/// Requests of at least this size are planes, packs or results.
const STORAGE: usize = 4096;

/// A repeated ordinary product requests its result and small task metadata
/// from the allocator, counted over all threads of the pool.
fn repeats_allocate_only_the_result<F: PanelCarrier + ConstField>(
    n: usize,
    entry: impl Fn(u64) -> F,
) {
    let field = std::any::type_name::<F>();
    let (a, b) = (filled(n, n, &entry), filled(n, n, &|x| entry(x + 5)));
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    release_every_thread();
    let result = n * n * size_of::<F>();
    let (cold, requests) = count_process(STORAGE, || gemm(&a, &b));
    assert!(requests.allocations > 1, "cold over {field}: {requests:?}");
    assert_eq!(cold, expected, "{field}");
    for call in [2, 3] {
        let (warm, requests) = count_process(STORAGE, || gemm(&a, &b));
        assert_eq!(warm, expected, "{field}");
        assert_eq!(
            (
                requests.allocations,
                requests.reallocations,
                requests.deallocations,
                requests.bytes
            ),
            (1, 0, 0, result as u64),
            "call {call} at order {n} over {field}"
        );
    }
    let kept = kept_bytes();
    let (_, all) = count_process(1, || gemm(&a, &b));
    assert!(
        all.bytes < (result + result / 8) as u64,
        "order {n} over {field}: {all:?} for a result of {result} bytes"
    );
    assert_eq!(kept_bytes(), kept, "{field}");
    release_every_thread();
}

fn small(x: u64) -> tower_fields::Fq2Small {
    tower_fields::Fq2Small::new(Fp::new(x % 7), Fp::new((x >> 3) % 7))
}

/// A square matrix over a runtime quadratic extension of `base`.
fn binary_quadratic(n: usize, base: Gf2mField) -> FieldMatrix<QuotientElement<Gf2mElement>> {
    // The first irreducible x^2 + x + c.
    let field = (1..)
        .find_map(|c| {
            let modulus = vec![base.element(c), base.one(), base.one()];
            QuotientField::new(base.zero(), FieldPoly::new(modulus)).ok()
        })
        .unwrap();
    let mask = (1 << base.extension_degree()) - 1;
    let entry = |x: u64| {
        let coefficients = vec![base.element(x & mask), base.element((x >> 5) & mask)];
        field.element(coefficients).unwrap()
    };
    let cells: Vec<_> = (0..(n * n) as u64).map(|i| entry(i * i + 31 * i)).collect();
    FieldMatrix::from_row_major(n, n, cells.into())
}

/// The middle field has $2^{16}$ elements in both towers. Its quadratic
/// extension has $2^{32}$.
fn binary_tower(
    n: usize,
    d: usize,
    prime: Gf2mField,
) -> FieldMatrix<QuotientElement<QuotientElement<Gf2mElement>>> {
    // The first irreducible x^r + x^(r-1) + ..., with low terms from `low`.
    fn extension<F: FieldIdentity>(r: usize, low: impl Fn(u64) -> Vec<F>) -> QuotientField<F> {
        (1..)
            .find_map(|i| {
                let mut modulus = low(i);
                let (zero, one) = (modulus[0].zero_like(), modulus[0].one_like());
                modulus.truncate(r - 1);
                modulus.resize(r - 1, zero.clone());
                modulus.extend([one.clone(), one]);
                QuotientField::new(zero, FieldPoly::new(modulus)).ok()
            })
            .unwrap()
    }
    let bits = prime.extension_degree();
    let digits = |x: u64| -> Vec<_> {
        (0..d)
            .map(|i| prime.element(x >> (i * bits) & ((1 << bits) - 1)))
            .collect()
    };
    let middle = extension(d, digits);
    let element = |x: u64| middle.element(digits(x)).unwrap();
    let field = extension(2, |i| vec![element(i)]);
    let cells = (0..(n * n) as u64).map(|i| {
        let coefficients = vec![element(i * i + 31 * i), element(i * 77 + 5)];
        field.element(coefficients).unwrap()
    });
    FieldMatrix::from_row_major(n, n, cells.collect())
}

/// $\mathbb{F}_{49}$ over the prime field with resource marker `M`.
struct Marked<M>(std::marker::PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<2> for Marked<M> {
    type BaseField = Fp<7, M>;
    const MODULUS: [Fp<7, M>; 2] = [Fp::new(4), Fp::new(0)];
}
fn marked<M: ResourceMarker>(x: u64) -> ConstQuotient<2, Marked<M>> {
    ConstQuotient::new([Fp::new(x % 7), Fp::new((x >> 3) % 7)])
}

fn quadratic_m31(x: u64) -> QuadraticM31 {
    let base = |x: u64| Fp::new(x.wrapping_mul(0x9e37_79b9) % 2_147_483_647);
    QuadraticM31::new([base(x), base(x + 3)])
}

fn cubic251(x: u64) -> Cubic251 {
    Cubic251::new(std::array::from_fn(|i| Fp::new((x * 7 + i as u64) % 251)))
}

fn repeated_ordinary_products() {
    on_pools(None, || {
        repeats_allocate_only_the_result(128, small);
        repeats_allocate_only_the_result(128, |x| {
            tower_fields::Fq6Small::new(small(x), small(x + 5), small(x + 9))
        });
        // Without the packed route the per-cell kernel requests small vectors.
        if m31_lent_route(128) {
            repeats_allocate_only_the_result(128, quadratic_m31);
        }
        for n in [64, 256] {
            repeats_allocate_only_the_result(n, cubic251);
        }
    });
}

/// After each product of a sequence, the thread keeps what the same product
/// leaves on a thread without scratch.
fn each_product_replaces_the_last() {
    on_pools(None, || {
        type Case<'a> = (&'a str, &'a dyn Fn());
        // Prepare the references before releasing scratch. Only the product
        // under test runs between a transition and the retained-byte check.
        fn product<F: PanelCarrier + ConstField>(
            (m, k, n): (usize, usize, usize),
            entry: impl Fn(u64) -> F,
        ) -> impl Fn() {
            let (a, b) = (filled(m, k, &entry), filled(k, n, &entry));
            let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
            move || assert_eq!(gemm(&a, &b), expected)
        }
        fn square<F: PanelCarrier>(a: FieldMatrix<F>, threshold: PanelThreshold) -> impl Fn() {
            let expected = gemm_with_panel_threshold(&a, &a, PanelThreshold::Generic);
            move || assert_eq!(gemm_with_panel_threshold(&a, &a, threshold), expected)
        }
        let forced = |threshold| {
            let cubic = carriers::const_quotient::<3, carriers::Gf343>(|x| Fp::new(x % 7));
            square(filled(64, 64, &cubic), threshold)
        };
        let binary = |degree, modulus| {
            let a = binary_quadratic(64, Gf2mField::new(degree, modulus));
            square(a, PanelThreshold::Karatsuba)
        };
        // Two inner fields below one runtime base type, degree and kernel.
        let tower = |d, prime| square(binary_tower(32, d, prime), PanelThreshold::Karatsuba);
        let cases: [Case<'_>; 12] = [
            ("((2^8)^2)^2 at 32", &tower(2, Gf2mField::new(8, 0x11b))),
            ("((2^4)^4)^2 at 32", &tower(4, Gf2mField::new(4, 0x13))),
            ("(2^8)^2 at 64", &binary(8, 0x11b)),
            ("(2^12)^2 at 64", &binary(12, 0x1053)),
            ("7^3 Karatsuba", &forced(PanelThreshold::Karatsuba)),
            (
                "7^3 evaluation",
                &forced(PanelThreshold::EvaluationInterpolation),
            ),
            ("7^2 at 128", &product((128, 128, 128), small)),
            ("7^2 at 65", &product((65, 64, 63), small)),
            ("7^2 narrow", &product((128, 33, 128), small)),
            ("M31^2 at 96", &product((96, 96, 96), quadratic_m31)),
            ("251^3 at 64", &product((64, 64, 64), cubic251)),
            (
                "7^6 at 64",
                &product((64, 64, 64), |x| {
                    tower_fields::Fq6Small::new(small(x), small(x + 5), small(x + 9))
                }),
            ),
        ];
        let fresh = cases.map(|(name, product)| {
            release_every_thread();
            product();
            let kept = kept_bytes();
            assert!(kept > 0, "{name}");
            kept
        });
        for (i, (from, first)) in cases.iter().enumerate() {
            for (j, (to, second)) in cases.iter().enumerate() {
                if i == j {
                    continue;
                }
                release_every_thread();
                for _ in 0..2 {
                    first();
                    second();
                    assert_eq!(kept_bytes(), fresh[j], "{from}, then {to}");
                }
                let elsewhere: usize = on_every_thread(kept_bytes).iter().sum();
                assert_eq!(elsewhere, fresh[j], "{from}, then {to}, on the pool");
            }
        }
        release_every_thread();
    });
}

/// Ordinary products inside pool work return their results, and release
/// empties every thread that ran one.
#[cfg(feature = "parallel")]
fn products_inside_pool_work() {
    use rayon::prelude::*;
    on_pools(None, || {
        let shapes = [(64, 64, 64), (65, 64, 63), (96, 33, 64), (64, 64, 64)];
        let operands = shapes.map(|(m, k, n)| (filled(m, k, &small), filled(k, n, &small)));
        let expected: Vec<_> = operands
            .iter()
            .map(|(a, b)| gemm_with_panel_threshold(a, b, PanelThreshold::Generic))
            .collect();
        for _ in 0..4 {
            let products: Vec<_> = (0..16usize)
                .into_par_iter()
                .map(|i| gemm(&operands[i % 4].0, &operands[i % 4].1))
                .collect();
            for (i, product) in products.iter().enumerate() {
                assert_eq!(product, &expected[i % 4]);
            }
        }
        assert!(on_every_thread(kept_bytes).iter().any(|&bytes| bytes > 0));
        release_every_thread();
    });
}

/// With retention prohibited, a product frees every plane and pack on every
/// thread before it returns.
fn prohibited_products_keep_nothing() {
    on_pools(Some(0), || {
        fn check<F: PanelCarrier + ConstField>(entry: impl Fn(u64) -> F) {
            let a = filled(128, 128, &entry);
            for _ in 0..2 {
                let (_product, requests) = count_process(STORAGE, || gemm(&a, &a));
                assert!(requests.allocations > 4, "{requests:?}");
                assert_eq!(requests.allocations, requests.deallocations + 1);
                assert!(on_every_thread(kept_bytes).iter().all(|&bytes| bytes == 0));
            }
        }
        check(small);
        check(quadratic_m31);
        check(cubic251);
    });
}

/// A product under `Prohibit`, set by the marker or by the runtime handle of
/// the base field, keeps no buffers under any retention bound. It frees those
/// of the last ordinary product, which an explicit bound holds in the bounded
/// list shared with elimination instead. `Prepare` keeps its buffers.
fn prohibited_fields_keep_nothing(retention: Option<usize>) {
    let bounded = retention.is_some();
    fn check<F: PanelCarrier>(
        bounded: bool,
        name: &str,
        keeps: bool,
        a: &FieldMatrix<F>,
        b: &FieldMatrix<F>,
    ) {
        let expected = gemm_with_panel_threshold(a, b, PanelThreshold::Generic);
        release_every_thread();
        let on_pool = || on_every_thread(kept_bytes).iter().sum::<usize>();
        if !keeps {
            let last = filled(128, 128, &small);
            gemm(&last, &last);
            assert!(on_pool() > 0);
        }
        let before = on_pool();
        for call in 0..2 {
            // Keep the result alive: it is the one allocation left.
            let (product, requests) = count_process(STORAGE, || {
                gemm_with_panel_threshold(a, b, PanelThreshold::Karatsuba)
            });
            assert_eq!(product, expected, "{name}");
            let kept = on_pool();
            if keeps {
                assert!(kept > 0, "{name}");
            } else {
                assert_eq!(kept, if bounded { before } else { 0 }, "{name}");
            }
            if !keeps && call == 1 {
                assert!(requests.allocations > 4, "{name}: {requests:?}");
                assert_eq!(
                    requests.allocations,
                    requests.deallocations + 1,
                    "{name}: {requests:?}"
                );
            }
        }
        let idle = idle_panel_bytes::<F::Base>();
        assert_eq!(idle > 0, keeps && bounded, "{name}: {idle} idle bytes");
        release_every_thread();
    }

    on_pools(retention, || {
        let a = filled(128, 128, &marked::<Prohibit>);
        check(bounded, "prohibited marker", false, &a, &a);
        let a = filled(128, 128, &marked::<Prepare>);
        check(bounded, "prepared marker", true, &a, &a);

        let runtime =
            |policy| binary_quadratic(128, Gf2mField::new(8, 0x11b).with_resources(policy));
        let [ordinary, prepared, prohibited] = [
            ResourcePolicy::Ordinary,
            ResourcePolicy::Prepare,
            ResourcePolicy::Prohibit,
        ]
        .map(runtime);
        check(bounded, "ordinary handle", true, &ordinary, &ordinary);
        check(bounded, "prepared handle", true, &prepared, &prepared);
        check(
            bounded,
            "prohibited handle",
            false,
            &prohibited,
            &prohibited,
        );
        check(
            bounded,
            "prohibited left handle",
            false,
            &prohibited,
            &ordinary,
        );
        check(
            bounded,
            "prohibited right handle",
            false,
            &ordinary,
            &prohibited,
        );
    });
}

/// A forced compact product leaves its vectors in the prime store under a
/// positive bound, and nothing on any thread under `Prohibit`.
fn prohibited_compact_products_keep_nothing() {
    fn check<M: ResourceMarker>() {
        let (a, b) = (
            filled(65, 64, &marked::<M>),
            filled(64, 63, &|x| marked::<M>(x + 5)),
        );
        let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
        release_every_thread();
        for _ in 0..2 {
            let product =
                gemm_with_panel_threshold(&a, &b, PanelThreshold::EvaluationInterpolation);
            assert_eq!(product, expected);
            let kept = on_every_thread(prime_gemm_scratch_bytes)
                .iter()
                .sum::<usize>();
            let keeps = M::POLICY != ResourcePolicy::Prohibit;
            assert_eq!(kept > 0, keeps, "{:?}", M::POLICY);
            let idle = on_every_thread(retained_thread_scratch_bytes);
            assert!(idle.iter().all(|&bytes| bytes == 0));
        }
        release_every_thread();
    }
    on_pools(Some(1), || {
        check::<Prohibit>();
        check::<Ordinary>();
    });
}

/// An operation that lends one panel workspace to all its products returns it
/// to the calling thread, unless the field prohibits retention.
fn prohibited_operations_keep_no_panels() {
    fn check<M: ResourceMarker>() {
        let keeps = M::POLICY != ResourcePolicy::Prohibit;
        let a = filled(128, 128, &marked::<M>);
        let panels = idle_panel_bytes::<Fp<7, M>>;
        let regular = elimination_loans::dense(128, marked::<M>);
        let p = FieldPoly::new((1..4).map(marked::<M>).collect::<Vec<_>>());
        let square = gemm_with_panel_threshold(&a, &a, PanelThreshold::Generic);
        let expected = FieldMatrix::from_row_major(
            128,
            128,
            (0..128 * 128)
                .map(|cell| {
                    let (i, j) = (cell / 128, cell % 128);
                    let constant = if i == j { marked(1) } else { marked(0) };
                    marked::<M>(3) * square.get(i, j) + marked::<M>(2) * a.get(i, j) + constant
                })
                .collect(),
        );
        for _ in 0..2 {
            release_every_thread();
            assert_eq!(p.eval_at_matrix(&a), expected);
            assert_eq!(panels() > 0, keeps, "Horner under {:?}", M::POLICY);
            release_every_thread();
            let inverse = PANELS.on(&regular).inv().expect("an invertible matrix");
            assert_eq!(panels() > 0, keeps, "inverse under {:?}", M::POLICY);
            assert_eq!(gemm(&regular, &inverse), FieldMatrix::identity(128));
        }
        release_every_thread();
    }
    on_pools(Some(usize::MAX), || {
        check::<Prohibit>();
        check::<Ordinary>();
    });
}

/// Without retention, each automatic product allocates its planes and frees
/// them before it returns, and leaves a held workspace's buffers alone.
fn automatic_products_free_their_planes() {
    install_bound(0);
    on_serial_worker(|| {
        type F = tower_fields::Fq2Small;
        let n = 64;
        let a = FieldMatrix::new(n, n, F::new(Fp::new(3), Fp::new(5)));
        let output = (n * n * size_of::<F>()) as u64;
        // Four operand planes, before any sum or product.
        let planes = (4 * n * n * size_of::<Fp<7>>()) as u64;
        let mut out = FieldMatrix::zeros(n, n);
        let mut workspace = PanelWorkspace::new();
        held_product(&a, &mut out, &mut workspace);
        gemm_with_panel_threshold(&a, &a, PanelThreshold::Karatsuba);
        for _ in 0..2 {
            let (product, requests) =
                count(|| gemm_with_panel_threshold(&a, &a, PanelThreshold::Karatsuba));
            assert_eq!(product, out);
            assert!(requests.bytes >= output + planes, "{requests:?}");
            // Only the returned matrix outlives the call.
            assert_eq!(
                requests.allocations,
                requests.deallocations + 1,
                "{requests:?}"
            );
            assert_eq!(kept_bytes(), 0);
            let held = held_product(&a, &mut out, &mut workspace);
            assert!(held.is_zero(), "held workspace: {held:?}");
        }
    });
}

/// Bytes of the plane iterators and row-block slices of a serial compact product.
fn compact_block_metadata<const D: usize, B: FiniteField>() -> usize {
    D * size_of::<std::slice::ChunksMut<'static, B>>()
        + size_of::<Vec<&mut [B]>>()
        + D * size_of::<&mut [B]>()
}

fn check<const D: usize, C: ConstQuotientConfig<D>>(
    threshold: PanelThreshold,
    retained: bool,
    exact_compact_request: bool,
) {
    type F<const D: usize, C> = ConstQuotient<D, C>;
    let n = 64;
    let a = FieldMatrix::new(n, n, F::<D, C>::one());
    let product = || count(|| gemm_with_panel_threshold(&a, &a, threshold));
    release_thread_scratch();
    let (cold, cold_requests) = product();
    let output_bytes = (n * n * size_of::<F<D, C>>()) as u64;
    let plane_bytes = (n * n * size_of::<C::BaseField>()) as u64;
    assert!(cold_requests.bytes >= output_bytes + plane_bytes);
    for _ in 0..2 {
        let (warm, requests) = product();
        assert_eq!(cold, warm);
        // After the returned matrix, even one fresh panel would exceed this budget.
        assert_eq!(
            requests.bytes < output_bytes + plane_bytes,
            retained,
            "requested {} bytes including {output_bytes} output bytes",
            requests.bytes
        );
        if exact_compact_request {
            // The one output is joined by the plane iterators and row-block slices.
            let block_metadata_bytes = compact_block_metadata::<D, C::BaseField>();
            assert_eq!(
                (
                    requests.allocations,
                    requests.reallocations,
                    requests.deallocations,
                    requests.bytes
                ),
                (4, 0, 3, output_bytes + block_metadata_bytes as u64),
                "warm compact product: {requests:?}; row-block metadata {block_metadata_bytes} bytes"
            );
        }
    }
    release_thread_scratch();
    assert!(product().1.bytes >= output_bytes + plane_bytes);
}

struct Gf251Cubic;
impl ConstQuotientConfig<3> for Gf251Cubic {
    type BaseField = Fp<251>;
    const MODULUS: [Fp<251>; 3] = [Fp::new(4), Fp::new(1), Fp::new(0)];
}

#[cfg(feature = "parallel")]
struct Gf7Octic;
#[cfg(feature = "parallel")]
impl ConstQuotientConfig<8> for Gf7Octic {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 8] = [
        Fp::new(3),
        Fp::new(1),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
    ];
}

// Count from the submitting thread. Keep the cold result alive while measuring
// the warm call, so its outputs cannot furnish the warm call's storage.
fn check_warm_allocations<R: Eq + std::fmt::Debug>(
    call: impl Fn() -> R,
    output_bytes: usize,
    temporary_count: usize,
    temporary_size: usize,
) {
    check_warm_allocation_budget(
        call,
        output_bytes,
        temporary_size,
        temporary_count * temporary_size,
    );
}

fn check_warm_allocation_budget<R: Eq + std::fmt::Debug>(
    call: impl Fn() -> R,
    output_bytes: usize,
    warm_extra: usize,
    temporary_bytes: usize,
) {
    release_thread_scratch();
    let (cold, cold_requests) = count(&call);
    let (warm, warm_requests) = count(&call);
    assert_eq!(cold, warm);
    assert!(warm_requests.bytes >= output_bytes as u64);
    assert!(
        warm_requests.bytes < (output_bytes + warm_extra) as u64,
        "warm {warm_requests:?}, outputs {output_bytes}, extra bound {warm_extra}"
    );
    assert!(
        cold_requests.bytes >= warm_requests.bytes + temporary_bytes as u64,
        "cold {cold_requests:?}, warm {warm_requests:?}, temporary payload {temporary_bytes}"
    );
    release_thread_scratch();
    assert!(count(call).1.bytes >= warm_requests.bytes + temporary_bytes as u64);
}

fn full_rank<const D: usize, C: ConstQuotientConfig<D>>(n: usize) {
    type F<const D: usize, C> = ConstQuotient<D, C>;
    let a = FieldMatrix::<F<D, C>>::identity(n);
    let rhs = gf2_core::field::FieldVec::zeros(n);
    let matrix = n * n * size_of::<F<D, C>>();
    check_warm_consuming_ple(Routes::AUTOMATIC, &a, matrix / 4);
    check_warm_allocations(
        || a.solve(&rhs).unwrap(),
        matrix + matrix / n,
        1,
        matrix / 4,
    );
    check_warm_allocation_budget(|| a.inv().unwrap(), 2 * matrix, matrix, matrix / 4);
}

fn elimination_cells() {
    install_bound(usize::MAX);
    #[cfg(feature = "parallel")]
    octic_on_worker();
    let check_cells = || {
        full_rank::<2, carriers::Gf49A>(256);
        full_rank::<2, carriers::Gf961>(256);
        full_rank::<3, Gf251Cubic>(256);
        type F = ConstQuotient<3, Gf251Cubic>;
        let n = 256;
        let r = n / 2;
        let mut a = FieldMatrix::new(n, n, F::zero());
        for i in 0..r {
            a.set(i, n - r - 1 + i, F::one());
            a.set(i, n - 1, F::one());
        }
        let matrix = n * n * size_of::<F>();
        check_warm_consuming_ple(Routes::AUTOMATIC, &a, matrix / 2);
        let rhs = gf2_core::field::FieldVec::zeros(n);
        check_warm_allocation_budget(
            || {
                assert!(a.solve(&rhs).is_none());
            },
            matrix,
            matrix / 2,
            matrix / 16,
        );
        check_warm_allocations(|| a.rref(), matrix, 2, r * r * size_of::<F>());
    };
    on_serial_worker(check_cells);
}

#[cfg(feature = "parallel")]
fn octic_on_worker() {
    let n = 64;
    type F = ConstQuotient<8, Gf7Octic>;
    let a = FieldMatrix::<F>::identity(n);
    rayon::ThreadPoolBuilder::new()
        .num_threads(6)
        .build()
        .unwrap()
        .install(|| {
            // Each unit pivot needs a polynomial inverse. Bound the matrix
            // temporaries separately from those field-arithmetic allocations.
            let (_, inverse) = count(|| std::hint::black_box(F::one()).inv().unwrap());
            let half_matrix = n * n * size_of::<F>() / 2;
            check_warm_consuming_ple(
                Routes::AUTOMATIC,
                &a,
                n * inverse.bytes as usize + half_matrix - 1,
            );
        });
}

/// `metadata` bounds the bytes a warm call requests beyond its output: the panel
/// route's small per-call vectors and, for the medium prime, the transposed
/// right operand. The thread's prime GEMM scratch retains every other buffer.
fn warm_lone_product<F: ConstField>(metadata: u64, entry: impl Fn(usize, usize) -> F) {
    let n = 256;
    let mut a = FieldMatrix::new(n, n, F::zero());
    for i in 0..n {
        for j in 0..n {
            a.set(i, j, entry(i, j));
        }
    }
    gemm(&a, &a);
    let (_, requests) = count(|| gemm(&a, &a));
    let output = (n * n * size_of::<F>()) as u64;
    assert!(
        requests.bytes >= output && requests.bytes - output <= metadata,
        "warm lone product over {}: {requests:?}",
        std::any::type_name::<F>()
    );
}

fn install_bound(bound: usize) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors
        .gemm
        .with_panel_workspace_retention_bytes(Some(bound));
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

fn on_serial_worker<R: Send>(test: impl FnOnce() -> R + Send) -> R {
    #[cfg(feature = "parallel")]
    return rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(test);
    #[cfg(not(feature = "parallel"))]
    test()
}

// Checking out the panel part over base `B` removes its planes, and those of
// the parts it lends to its base products, from the idle total.
fn assert_retained_plane<B: FiniteField>(plane_bytes: usize) {
    let idle = retained_thread_scratch_bytes();
    B::with_panel_workspace(|_| {
        assert!(idle >= retained_thread_scratch_bytes() + plane_bytes);
    });
}

fn tower_product() {
    install_bound(usize::MAX);
    on_serial_worker(|| {
        let n = 64;
        let a = FieldMatrix::<tower_fields::Fq6Small>::identity(n);
        let output = n * n * size_of::<tower_fields::Fq6Small>();
        let prime_plane = n * n * size_of::<Fp<7>>();
        check_warm_allocations(
            || gemm_with_panel_threshold(&a, &a, PanelThreshold::Karatsuba),
            output,
            1,
            prime_plane,
        );
        assert_retained_plane::<Fp<7>>(prime_plane);
    });
}

/// Exercise the coefficient panels in the Schur update.
const PANELS: Routes = Routes::AUTOMATIC.with_table_budget(Some(1));

fn tower_ple() {
    install_bound(usize::MAX);
    on_serial_worker(|| {
        let n = 128;
        let a = FieldMatrix::<tower_fields::Fq6Small>::identity(n);
        // The top-level Schur update is an order-n/2 tower product.
        let prime_plane = (n / 2) * (n / 2) * size_of::<Fp<7>>();
        check_warm_consuming_ple(PANELS, &a, prime_plane);
        // The elimination's panel part over GF(7^2) holds the prime planes
        // of its base products.
        assert_retained_plane::<tower_fields::Fq2Small>(prime_plane);
    });
}

fn aggregate_cap() {
    type Prime = Fp<7>;
    type Base = tower_fields::Fq2Small;
    let prime = size_of::<PanelWorkspace<Prime>>();
    let base = size_of::<PanelWorkspace<Base>>();
    let bound = prime.max(base) + prime.min(base) / 2;
    install_bound(bound);
    let use_prime = || Prime::with_panel_workspace(|_| ());
    let use_base = || Base::with_panel_workspace(|_| ());
    // Resolve the host selectors outside the allocation count.
    use_prime();
    release_thread_scratch();
    assert_eq!(
        count(use_prime).1.bytes,
        retained_thread_scratch_bytes() as u64
    );
    assert!((prime..=bound).contains(&retained_thread_scratch_bytes()));
    assert_eq!(
        count(use_base).1.bytes,
        retained_thread_scratch_bytes() as u64
    );
    assert!((base..=bound).contains(&retained_thread_scratch_bytes()));
    assert_eq!(count(use_base).1.bytes, 0);
    assert!(count(use_prime).1.bytes >= prime as u64);

    Prime::with_panel_workspace(|_| {
        use_base();
        assert!((base..=bound).contains(&retained_thread_scratch_bytes()));
        assert_eq!(count(use_base).1.bytes, 0);
    });
    assert!((prime..=bound).contains(&retained_thread_scratch_bytes()));
    assert_eq!(count(use_prime).1.bytes, 0);
    assert!(count(use_base).1.bytes >= base as u64);
    assert!(count(release_thread_scratch).1.deallocations > 0);
    assert_eq!(retained_thread_scratch_bytes(), 0);
    assert!(count(release_thread_scratch).1.is_zero());
}

// GF(2^8) Schur products and triangular leaves draw their byte scratch from
// the workspace an elimination lends them: a warm call requests nothing.
#[test]
fn warm_byte_schur_and_triangular_leaves_reuse_lent_scratch() {
    byte_leaves(Routes::AUTOMATIC);
}
fn byte_leaves(routes: Routes) {
    type F = Gf256<Poly11d>;
    let n = 128;
    let entry = |i: usize, j: usize| F::new(((i * 31 + j * 17 + i * j * 7) % 251) as u8);
    let mut a = FieldMatrix::new(n, n, F::zero());
    let mut lower = FieldMatrix::new(n, n, F::zero());
    let mut upper = FieldMatrix::new(n, n, F::zero());
    for i in 0..n {
        for j in 0..n {
            a.set(i, j, entry(i, j));
        }
        for j in 0..=i {
            let v = if i == j {
                F::new(1 + (i % 255) as u8)
            } else {
                entry(i, j)
            };
            lower.set(i, j, v);
            upper.set(j, i, v);
        }
    }
    // The hook's parameter type names the lent part.
    let mut part = Default::default();
    let mut out = a.clone();
    let mut schur = |out: &mut FieldMatrix<F>| {
        F::try_simd_schur_update(
            routes,
            &a.submat(.., ..),
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
            Some(&mut part),
        )
    };
    // The byte hooks run where a vector byte strip exists, and decline elsewhere.
    let strip = if cfg!(feature = "simd") {
        gf2_kernels_simd::gf256_region::detect().map_or(1, |backend| backend.gemm_strip)
    } else {
        1
    };
    if !schur(&mut out) {
        assert_eq!(strip, 1);
        return;
    }
    take_last_gf256_gemm_route();
    let (used, warm) = count(|| schur(&mut out));
    assert!(used && take_last_gf256_gemm_route().is_some());
    assert!(warm.is_zero(), "warm Schur update: {warm:?}");

    let mut part = Default::default();
    let mut rhs = a.clone();
    let mut leaves = |rhs: &mut FieldMatrix<F>| {
        F::try_triangular_leaf::<true>(
            gf2_core::reference::Routes::AUTOMATIC,
            &upper.submat(.., ..),
            &mut rhs.submat_mut(.., ..),
            Some(&mut part),
            UnitDiag::Stored,
        ) && F::try_triangular_leaf::<false>(
            gf2_core::reference::Routes::AUTOMATIC,
            &lower.submat(.., ..),
            &mut rhs.submat_mut(.., ..),
            Some(&mut part),
            UnitDiag::Stored,
        )
    };
    assert!(leaves(&mut rhs));
    let (used, warm) = count(|| leaves(&mut rhs));
    assert!(used);
    assert!(warm.is_zero(), "warm triangular leaves: {warm:?}");
}

// Every consuming PLE requests its permutation and pivot vectors.
fn check_warm_consuming_ple<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    other_bytes: usize,
) -> usize {
    release_thread_scratch();
    let input = a.clone();
    let (cold, cold_requests) = count(|| routes.own(input).ple());
    let input = a.clone();
    let (warm, requests) = count(|| routes.own(input).ple());
    assert_eq!(cold, warm);
    let (m, n) = a.shape();
    let output_bytes = (m + m.min(n)) * size_of::<usize>();
    if other_bytes == 0 {
        assert_eq!(
            (requests.allocations, requests.reallocations, requests.bytes),
            (2, 0, output_bytes as u64),
            "warm {}×{} PLE over {}: {requests:?}",
            m,
            n,
            std::any::type_name::<F>()
        );
    }
    assert!(requests.bytes >= output_bytes as u64);
    assert!(
        requests.bytes <= (output_bytes + other_bytes) as u64,
        "warm {}×{} PLE over {}: {requests:?}",
        m,
        n,
        std::any::type_name::<F>()
    );
    assert!(cold_requests.bytes > requests.bytes);
    warm.rank()
}

fn warm_dense_ple_requests_outputs<F: ConstField>(entry: impl Fn(usize, usize) -> F) {
    let n = 256;
    let mut a = FieldMatrix::new(n, n, F::zero());
    for i in 0..n {
        for j in 0..n {
            a.set(i, j, entry(i, j));
        }
    }
    let rank = check_warm_consuming_ple(Routes::AUTOMATIC, &a, 0);
    assert!(rank >= n - 2, "rank {rank}");
}

fn warm_dense_ple_cells() {
    install_bound(usize::MAX);
    // A multiplicative hash, so the matrix is dense and of full rank in practice.
    let mix = |i: usize, j: usize| {
        let x = ((i << 16 | j) as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (x ^ x >> 31) as usize
    };
    on_serial_worker(|| {
        warm_dense_ple_requests_outputs(|i, j| Gf256::<Poly11d>::new((mix(i, j) % 256) as u8));
        warm_dense_ple_requests_outputs(|i, j| Fp::<251>::new((mix(i, j) % 251) as u64));
        warm_dense_ple_requests_outputs(|i, j| Fp::<65521>::new((mix(i, j) % 65521) as u64));
    });
}

// An order-256 cubic PLE keeps an elimination part, charged first, and a
// panel part for its `Fp<251>` Schur products.
const PLE_ORDER: usize = 256;
type Cubic251 = ConstQuotient<3, Gf251Cubic>;
const PLE_BLOCK: usize = (PLE_ORDER / 2) * (PLE_ORDER / 2) * size_of::<Cubic251>();
const BOUND_VAR: &str = "GF2_PARTIAL_FIT_BOUND";

fn cubic_ple() -> impl Fn() -> gf2_core::Ple<FieldMatrix<Cubic251>> {
    let a = FieldMatrix::<Cubic251>::identity(PLE_ORDER);
    move || a.clone().ple()
}

/// The idle elimination and panel charges after repeated factorizations.
fn ple_parts(calls: usize) -> (usize, usize) {
    let factor = cubic_ple();
    for _ in 0..calls {
        factor();
    }
    let total = retained_thread_scratch_bytes();
    // Checking out the panel part leaves the elimination part idle.
    let elimination = Fp::<251>::with_panel_workspace(|_| retained_thread_scratch_bytes());
    (elimination, total - elimination)
}

// Without a bound, measures both parts and reruns this case in fresh
// processes at the bounds around the elimination and joint charges.
fn partial_fit_boundaries(module: &str) {
    let Ok(bound) = std::env::var(BOUND_VAR) else {
        install_bound(usize::MAX);
        let (elimination, panels) = on_serial_worker(|| ple_parts(2));
        assert!(
            elimination >= PLE_BLOCK && panels > 0,
            "{elimination} {panels}"
        );
        let joint = elimination + panels;
        for bound in [joint, joint - 1, elimination, elimination - 1] {
            support::fresh_tuning_process_with_env(
                "partial_fit_at_the_part_boundaries",
                module,
                &[
                    (BOUND_VAR, bound.to_string()),
                    ("GF2_PARTIAL_FIT_PARTS", format!("{elimination} {panels}")),
                ],
            )
            .unwrap_or_else(|error| panic!("bound {bound}: {error}"));
        }
        return;
    };
    let bound: usize = bound.parse().unwrap();
    let parts = std::env::var("GF2_PARTIAL_FIT_PARTS").unwrap();
    let (elimination, panels) = parts.split_once(' ').unwrap();
    let (elimination, panels): (usize, usize) =
        (elimination.parse().unwrap(), panels.parse().unwrap());
    let keep_elimination = elimination <= bound;
    let left = if keep_elimination {
        bound - elimination
    } else {
        bound
    };
    let expected = (
        if keep_elimination { elimination } else { 0 },
        if panels <= left { panels } else { 0 },
    );
    install_bound(bound);
    on_serial_worker(|| {
        let factor = cubic_ple();
        // A first call settles one-time state; the counted cold call then
        // differs from a warm one only by what the thread retained.
        factor();
        release_thread_scratch();
        let (cold, cold_requests) = count(&factor);
        for _ in 0..2 {
            let (warm, warm_requests) = count(&factor);
            assert_eq!(cold, warm);
            assert_eq!(
                cold_requests.bytes > warm_requests.bytes,
                expected != (0, 0),
                "bound {bound}, cold {cold_requests:?}, warm {warm_requests:?}"
            );
            assert!(retained_thread_scratch_bytes() <= bound);
        }
        assert_eq!(ple_parts(0), expected, "bound {bound}");
    });
}

fn serial_products(bound: usize) {
    install_bound(bound);
    let check_both = || {
        check::<5, carriers::Gf243>(PanelThreshold::Karatsuba, bound == usize::MAX, false);
        check::<3, carriers::Gf343>(
            PanelThreshold::EvaluationInterpolation,
            bound == usize::MAX,
            bound == usize::MAX,
        );
    };
    on_serial_worker(check_both);
}

#[cfg(feature = "parallel")]
#[test]
fn elimination_call_allocations_are_independent_of_pool_width() {
    type F = Gf256<Poly11d>;

    fn cold<R>(call: impl FnOnce() -> R) -> (u64, u64) {
        release_thread_scratch();
        let requests = count(call).1;
        (requests.allocations, requests.reallocations)
    }

    // Exercise a byte workspace larger than a divided cache share. Keep
    // scalar-only builds small enough for the fast suite.
    let n = if gf2_core::gf2m::gf256_gemm_strip() > 1 {
        2048
    } else {
        128
    };
    let a = FieldMatrix::<F>::identity(n);
    let b = gf2_core::field::FieldVec::zeros(n);
    let requests = |workers| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(|| {
                FieldMatrix::<F>::identity(32).inv().unwrap();
                (
                    cold(|| a.inv().unwrap()),
                    cold(|| a.solve(&b).unwrap()),
                    cold(|| a.solve_batch(&a).unwrap()),
                )
            })
    };
    let serial = requests(1);
    for workers in [2, 12] {
        assert_eq!(requests(workers), serial, "{workers} workers");
    }
}

// A thread outside a pool keeps the buffers of its last product.
fn external_default_retains() {
    release_thread_scratch();
    let a = FieldMatrix::new(64, 64, ConstQuotient::<5, carriers::Gf243>::one());
    gemm_with_panel_threshold(&a, &a, PanelThreshold::Karatsuba);
    assert!(retained_thread_scratch_bytes() > 0);
}

#[test]
fn external_thread_retains_at_global_width_one() {
    support::fresh_tuning_process_with_env(
        "external_default_retains_child",
        module_path!(),
        &[("RAYON_NUM_THREADS", "1".to_owned())],
    )
    .unwrap();
}

support::fresh_tuning_test!(
    padded_byte_products_reuse_the_lent_right_operand,
    {
        let routes = Routes::AUTOMATIC.with_gf256_padding(
            gf2_core::reference::Gf256Padding::Lines(std::num::NonZeroUsize::MIN),
        );
        classical_loans(routes);
        on_serial_worker(|| {
            byte_leaves(routes);
            type F = Gf256<Poly11d>;
            let (m, k, n) = (7, 65, 64);
            let a = vec![F::one(); m * k];
            let b: Vec<_> = (0..k * n).map(|i| F::new((i % n + 1) as u8)).collect();
            let mut out = vec![F::zero(); m * n];
            let mut part = Default::default();
            for (loan, warm) in [(true, false), (true, true), (false, false)] {
                out.fill(F::zero());
                let (ran, requests) = count(|| {
                    F::try_simd_gemm_row_major(
                        routes,
                        &a,
                        &b,
                        m,
                        k,
                        n,
                        &mut out,
                        loan.then_some(&mut part),
                    )
                });
                assert!(ran);
                // Odd k leaves one copy of each repeated row in characteristic two.
                assert!(out.chunks_exact(n).all(|row| row == &b[..n]));
                if warm {
                    assert!(requests.is_zero(), "warm row-major pack: {requests:?}");
                }
            }
        });
    },
    external_default_retains_child,
    {
        external_default_retains();
    },
    tower_type_switch_and_nested_call_share_one_cap,
    {
        aggregate_cap();
    },
    fitting_tower_product_reuses_outer_and_prime_panels,
    {
        tower_product();
    },
    fitting_tower_ple_reuses_nested_panels,
    {
        tower_ple();
    },
    fitting_elimination_temporaries_allocate_once,
    {
        elimination_cells();
    },
    rref_with_metadata_growing_row_count_requests_only_its_outputs,
    {
        type F = Fp<7>;
        install_bound(usize::MAX);
        let seed = FieldMatrix::<F>::identity(1).rref_with_metadata();
        let mut a = FieldMatrix::<F>::zeros(16, 1);
        a.set(15, 0, F::one());
        let (rref, requests) = count(|| a.rref_with_metadata());
        assert_eq!(rref.pivot_cols, [0]);
        assert_eq!(rref.row_perm.indices()[0], 15);
        assert_eq!(seed.row_perm.indices(), [0]);
        // The scalar column needs only the returned matrix, pivots and permutation.
        assert_eq!(
            (requests.allocations, requests.reallocations),
            (3, 0),
            "{requests:?}"
        );
    },
    warm_plain_rref_requests_only_the_matrix,
    {
        type F = Fp<7>;
        install_bound(usize::MAX);
        let a = FieldMatrix::<F>::identity(16);
        let first = a.rref();
        let detailed = a.rref_with_metadata();
        let (warm, requests) = count(|| a.rref());
        assert_eq!(warm, first);
        assert_eq!(warm, (detailed.matrix, detailed.rank));
        assert_eq!(
            (requests.allocations, requests.reallocations),
            (1, 0),
            "{requests:?}"
        );
    },
    warm_public_panel_gemm_keeps_its_allocation_budget,
    {
        warm_public_panel_product();
    },
    held_workspace_owns_its_packing_buffers,
    {
        held_workspace_cells();
    },
    held_workspace_keeps_the_storage_of_concurrent_products,
    {
        #[cfg(feature = "parallel")]
        concurrent_workspace::keeps_its_storage(std::num::NonZeroUsize::MIN);
    },
    held_workspace_keeps_concurrent_storage_with_streamed_evaluation,
    {
        #[cfg(feature = "parallel")]
        concurrent_workspace::keeps_its_storage(std::num::NonZeroUsize::MAX);
    },
    repeated_ordinary_products_allocate_only_their_results,
    {
        repeated_ordinary_products();
    },
    each_ordinary_product_replaces_the_kept_buffers,
    {
        each_product_replaces_the_last();
    },
    ordinary_products_inside_pool_work,
    {
        #[cfg(feature = "parallel")]
        products_inside_pool_work();
    },
    prohibited_ordinary_products_keep_nothing_on_any_thread,
    {
        prohibited_products_keep_nothing();
    },
    prohibited_fields_keep_nothing_by_default,
    {
        prohibited_fields_keep_nothing(None);
    },
    prohibited_fields_keep_nothing_under_a_bound,
    {
        prohibited_fields_keep_nothing(Some(usize::MAX));
    },
    prohibited_compact_products_keep_nothing_under_a_bound,
    {
        prohibited_compact_products_keep_nothing();
    },
    prohibited_operations_keep_no_panel_workspace,
    {
        prohibited_operations_keep_no_panels();
    },
    zero_retention_frees_automatic_planes_within_the_call,
    {
        automatic_products_free_their_planes();
    },
    warm_dense_ple_requests_only_its_outputs,
    {
        warm_dense_ple_cells();
    },
    held_nested_and_flat_products_reuse_compact_scratch_at_one_byte,
    {
        nested_tower::held_products_reuse_compact_scratch();
    },
    ordinary_prime_product_reuses_packing_at_one_byte,
    {
        nested_tower::ordinary_prime_product_reuses_packing();
    },
    ordinary_compact_products_keep_their_scratch_in_the_prime_store,
    {
        nested_tower::ordinary_products_keep_compact_scratch();
    },
    release_on_every_thread_frees_compact_scratch,
    {
        nested_tower::release_frees_compact_scratch();
    },
    zero_retention_frees_compact_scratch_within_the_call,
    {
        nested_tower::zero_retention_frees_compact_scratch();
    },
    elimination_lends_nested_and_concurrent_prime_products,
    {
        elimination_loans::lends_every_prime_product();
    },
    warm_lone_gemm_requests_only_its_output,
    {
        install_bound(usize::MAX);
        on_serial_worker(|| {
            let coord = |i: usize, j: usize| (i * 31 + j * 7) as u64;
            warm_lone_product(0, |i, j| Gf256::<Poly11d>::new((i * 31 + j * 7) as u8));
            warm_lone_product(0, |i, j| Fp::<7>::new(((i * 31 + j * 7) % 7) as u64));
            warm_lone_product(0, |i, j| Fp::<251>::new(((i * 31 + j * 7) % 251) as u64));
            // The medium prime's classical hooks read a transposed copy of the
            // right operand, built per lone call.
            let transposed = (256 * 256 * size_of::<Fp<65521>>()) as u64;
            warm_lone_product(transposed, |i, j| {
                Fp::<65521>::new(((i * 31 + j * 7) % 65521) as u64)
            });
            // The scalar Mersenne31 fallback also transposes the right operand.
            let m31_lent = m31_lent_route(256);
            let block_transpose = if m31_lent { 0 } else { transposed };
            warm_lone_product(block_transpose, |i, j| {
                Fp::<2147483647>::new(((i * 31 + j * 7) % 65521) as u64)
            });
            let ext = carriers::const_quotient::<2, carriers::Gf49A>(|x| Fp::<7>::new(x % 7));
            warm_lone_product(4096, |i, j| ext(coord(i, j)));
            let ext = carriers::const_quotient::<2, carriers::Gf961>(|x| Fp::<31>::new(x % 31));
            warm_lone_product(4096, |i, j| ext(coord(i, j)));
            let ext = carriers::const_quotient::<5, carriers::Gf243>(|x| Fp::<3>::new(x % 3));
            warm_lone_product(4096, |i, j| ext(coord(i, j)));
        });
    },
    partial_fit_at_the_part_boundaries,
    {
        partial_fit_boundaries(module_path!());
    },
    fitting_serial_temporaries_allocate_once,
    {
        serial_products(usize::MAX);
    },
    oversized_serial_temporaries_allocate_per_call,
    {
        serial_products(64 * 64 * size_of::<Fp<3>>());
    },
    zero_disables_retention,
    {
        serial_products(0);
    }
);

/// Warm PLE requests of the additional carriers listed by @/issue/4681d2c3.
mod listed_fields {
    use super::*;
    use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};

    struct Degree128;
    impl Gf2mWideConfig<2> for Degree128 {
        const M: usize = 128;
        const MODULUS: [u64; 2] = [0x87, 0];
    }

    fn warm_ple_requests<F: ConstField>(entry: impl Fn(u64) -> F) -> (u64, u64, u64) {
        let n = PLE_ORDER;
        let mut a = FieldMatrix::new(n, n, F::zero());
        for i in 0..n {
            for j in 0..n {
                let x = ((i << 16 | j) as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                a.set(i, j, entry(x ^ x >> 31));
            }
        }
        release_thread_scratch();
        a.clone().ple();
        let input = a.clone();
        let (_, requests) = count(|| input.ple());
        (requests.allocations, requests.reallocations, requests.bytes)
    }

    #[test]
    fn warm_ple_requests_of_the_listed_fields() {
        install_bound(usize::MAX);
        let outputs = (2 * PLE_ORDER * size_of::<usize>()) as u64;
        let budget = (2, 0, outputs);
        on_serial_worker(|| {
            let wide = warm_ple_requests(|x| Gf2mWide::<2, Degree128>::new([x, x.rotate_left(7)]));
            assert_eq!(wide, budget, "multiword GF(2^128)");
            let word16 = warm_ple_requests(carriers::Gf2m16::from_u64);
            let word32 = warm_ple_requests(carriers::Gf2m32::from_u64);
            assert_eq!([word16, word32], [budget; 2], "GF(2^16) and GF(2^32)");
            let tower = warm_ple_requests(|x| {
                carriers::Gf49Tower::new(Fp::new(x % 7), Fp::new((x >> 8) % 7))
            });
            let quotient = warm_ple_requests(carriers::const_quotient::<2, carriers::Gf961>(|s| {
                Fp::new(s % 31)
            }));
            assert_eq!([tower, quotient], [budget; 2], "tower and quotient");
        });
    }
}

/// Compact evaluation over a quadratic-over-cubic tower of `F_31`, by a holder
/// of its workspace and in ordinary products.
mod nested_tower {
    use super::*;
    use gf2_core::field::{FlatPresentation, FlatShape};
    use gf2_core::gfpn::{CubicExt, ExtConfig, QuadraticExt};

    struct Cubic;
    impl ExtConfig for Cubic {
        type BaseField = Fp<31>;
        const NON_RESIDUE: Fp<31> = Fp::new(3);
    }

    /// $x^6 - 3$ over $\mathbb{F}_{31}$, the tower's power-basis presentation.
    struct Sextic;
    impl ConstQuotientConfig<6> for Sextic {
        type BaseField = Fp<31>;
        const MODULUS: [Fp<31>; 6] = [
            Fp::new(28),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
        ];
    }

    struct Quadratic;
    impl ExtConfig for Quadratic {
        type BaseField = CubicExt<Cubic>;
        const NON_RESIDUE: CubicExt<Cubic> = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
    }

    /// The same tower with the compiled presentation of the comparison grid.
    struct FlatQuadratic;
    impl ExtConfig for FlatQuadratic {
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            ConstQuotient::<6, Sextic>::for_tower(
                shape,
                QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
            )
        }
        type BaseField = CubicExt<Cubic>;
        const NON_RESIDUE: CubicExt<Cubic> = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
    }

    fn matrix<F: ConstField>(n: usize, entry: impl Fn(u64) -> F) -> FieldMatrix<F> {
        let mut a = FieldMatrix::new(n, n, F::zero());
        for i in 0..n {
            for j in 0..n {
                a.set(i, j, entry((i * 31 + j * 7) as u64));
            }
        }
        a
    }

    fn tower_matrix<C: ExtConfig<BaseField = CubicExt<Cubic>>>(
        n: usize,
    ) -> FieldMatrix<QuadraticExt<C>> {
        let prime = |x: u64| Fp::<31>::new(x % 31);
        let cubic = |x: u64| CubicExt::<Cubic>::new(prime(x), prime(x >> 3), prime(x + 5));
        matrix(n, |x| QuadraticExt::<C>::new(cubic(x), cubic(x + 9)))
    }

    /// Bytes a cold lone product requests beyond its output, and how many of
    /// them a warm one saves.
    fn saved_by_warming<F: ConstField>(a: &FieldMatrix<F>) -> (u64, u64) {
        let output = (a.rows() * a.cols() * size_of::<F>()) as u64;
        release_thread_scratch();
        let (_, cold) = count(|| gemm(a, a));
        let (_, warm) = count(|| gemm(a, a));
        (cold.bytes - output, cold.bytes - warm.bytes)
    }

    fn prime_product() -> (u64, u64) {
        saved_by_warming(&matrix(256, |x| Fp::<31>::new(x % 31)))
    }

    pub(super) fn ordinary_prime_product_reuses_packing() {
        install_bound(1);
        on_serial_worker(|| {
            let (scratch, saved) = prime_product();
            assert!(scratch > 0 && saved > 0, "{saved} of {scratch}");
            assert!(prime_gemm_scratch_bytes() > 0);
        });
    }

    pub(super) fn held_products_reuse_compact_scratch() {
        // A bound of one byte sheds every panel plane of an ordinary product.
        install_bound(1);
        on_serial_worker(|| {
            let n = 256;
            let (scratch, _) = prime_product();
            assert!(scratch > 0, "the prime base holds scratch at order {n}");
            release_thread_scratch();

            let nested = tower_matrix::<Quadratic>(n);
            let mut workspace = PanelWorkspace::new();
            let mut nested_out = FieldMatrix::zeros(n, n);
            let cold = held_product(&nested, &mut nested_out, &mut workspace);
            let warm = held_product(&nested, &mut nested_out, &mut workspace);
            let saved = cold.bytes.saturating_sub(warm.bytes);
            assert!(
                saved >= scratch / 4,
                "nested panel route: {saved} of {scratch}"
            );

            let flat = tower_matrix::<FlatQuadratic>(n);
            let mut panel = Default::default();
            let mut product = || {
                gf2_core::field::matrix::gemm_flat_with_workspace_for_test(&flat, &flat, &mut panel)
                    .expect("the flat presentation admits this product")
            };
            let (flat_out, cold) = count(&mut product);
            let (warm_out, warm) = count(&mut product);
            let saved = cold.bytes.saturating_sub(warm.bytes);
            assert!(saved >= scratch / 4, "flat route: {saved} of {scratch}");
            assert_eq!(warm_out, flat_out);

            // The holder owns every buffer.
            assert_eq!(kept_bytes(), 0);
            assert_eq!(nested_out, gemm(&nested, &nested));
            assert_eq!(flat_out, gemm(&flat, &flat));
        });
    }

    fn keeps_compact_scratch<F: ConstField>(a: &FieldMatrix<F>) {
        release_thread_scratch();
        let cold = gemm(a, a);
        let kept = prime_gemm_scratch_bytes();
        assert!(kept > 0);
        assert_eq!(retained_thread_scratch_bytes(), 0);
        let (warm, requests) = count(|| gemm(a, a));
        assert_eq!(warm, cold);
        assert_eq!(kept_bytes(), kept);
        // While the store is in use, a product allocates its own vectors.
        use gf2_core::field::panel_gemm::with_prime_gemm_scratch_borrowed;
        let (nested, fresh) = count(|| with_prime_gemm_scratch_borrowed(|| gemm(a, a)));
        assert_eq!(nested, cold);
        assert!(
            fresh.bytes >= requests.bytes + kept as u64,
            "{fresh:?} beside {requests:?} for {kept} kept bytes"
        );
        assert_eq!(kept_bytes(), kept);
    }

    pub(super) fn ordinary_products_keep_compact_scratch() {
        install_bound(1);
        on_serial_worker(|| {
            keeps_compact_scratch(&tower_matrix::<Quadratic>(256));
            let a = tower_matrix::<FlatQuadratic>(256);
            keeps_compact_scratch(&a);
            let (expected, owned) = count(|| gemm(&a, &a));
            let (actual, leaf) = count(|| {
                gf2_core::field::winograd::gemm_winograd_with_threshold(&a, &a, usize::MAX)
            });
            assert_eq!(actual, expected);
            assert_eq!(leaf, owned);
        });
    }

    pub(super) fn release_frees_compact_scratch() {
        on_pools(Some(1), || {
            fn check<F: ConstField>(a: &FieldMatrix<F>) {
                gemm(a, a);
                assert!(on_every_thread(kept_bytes).iter().any(|&bytes| bytes > 0));
                release_every_thread();
            }
            check(&tower_matrix::<Quadratic>(128));
            check(&tower_matrix::<FlatQuadratic>(128));
        });
    }

    pub(super) fn zero_retention_frees_compact_scratch() {
        on_pools(Some(0), || {
            fn check<F: ConstField>(a: &FieldMatrix<F>) {
                gemm(a, a);
                assert!(on_every_thread(kept_bytes).iter().all(|&bytes| bytes == 0));
            }
            check(&tower_matrix::<Quadratic>(128));
            check(&tower_matrix::<FlatQuadratic>(128));
        });
    }
}

/// Requests of concurrent base products through a held workspace, summed over
/// the workers of the pool.
#[cfg(feature = "parallel")]
mod concurrent_workspace {
    use super::*;
    use gf2_core::field::matrix::observe_gemm;
    use gf2_core::field::panel_gemm::{last_panel_observation, PanelRoute};
    use gf2_core::reference::{panel_gemm_with_workspace, Extent, PanelSchedule};
    use std::num::NonZeroUsize;

    const WORKERS: usize = 4;

    /// Bytes of call-local vectors allowed per base product.
    const METADATA_PER_PRODUCT: usize = 1536;

    /// `split_order` is an order at which the base products split their rows.
    fn check<const D: usize, C: ConstQuotientConfig<D>>(
        routes: Routes,
        coordinate: fn(u64) -> C::BaseField,
        algorithm: PanelAlgorithm,
        split_order: Option<usize>,
        failures: &mut Vec<String>,
    ) where
        ConstQuotient<D, C>: PanelCarrier<Base = C::BaseField>,
    {
        type F<const D: usize, C> = ConstQuotient<D, C>;
        let entry = carriers::const_quotient::<D, C>(coordinate);
        let matrix = |m: usize, n: usize, salt: u64| {
            let cells = (0..(m * n) as u64).map(|i| entry(salt + i * i));
            FieldMatrix::from_row_major(m, n, cells.collect())
        };
        // A dropped pool can leave worker TLS destructors allocating
        // Crossbeam queue nodes during the next carrier's process-wide count.
        // Join the native threads so their teardown is complete.
        let mut workers = Vec::with_capacity(WORKERS);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WORKERS)
            .spawn_handler(|worker| {
                workers.push(std::thread::Builder::new().spawn(move || worker.run())?);
                Ok(())
            })
            .build()
            .unwrap();
        // The count covers the process, and a worker allocates its job queue
        // when its thread starts and its Crossbeam participant when it first
        // looks for work. A broadcast job is stolen by its own worker, so both
        // exist once every worker has run one. The reference products use the
        // global pool.
        rayon::broadcast(|_| ());
        pool.broadcast(|_| ());
        let mut workspace = PanelWorkspace::new();
        workspace.set_algorithm(Some(algorithm));
        let order = split_order.unwrap_or(128);
        // Plane sizes that grow, shrink and trade places between the operands
        // and the result.
        for (m, k, n) in [
            (64, 65, 96),
            (64, 128, 96),
            (127, 96, 65),
            (128, 65, 127),
            (order, order, order),
            (65, 128, 64),
        ] {
            let (a, b) = (matrix(m, k, 3), matrix(k, n, 5));
            let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
            let mut out = FieldMatrix::zeros(m, n);
            for call in 1..=4 {
                // Counted inside the pool: entering it can allocate a queue block.
                let ((route, _observed), Counts { bytes, largest, .. }) = pool.install(|| {
                    count_process(0, || {
                        let mut out = out.submat_mut(.., ..);
                        let (one, zero) = (F::<D, C>::one(), F::<D, C>::zero());
                        let ((), observed) = observe_gemm(|| {
                            panel_gemm_with_workspace(
                                routes,
                                &one,
                                &a,
                                &b,
                                &zero,
                                &mut out,
                                &mut workspace,
                            )
                        });
                        (last_panel_observation(), observed)
                    })
                });
                let label = format!(
                    "{}, {algorithm:?}, {m}x{k}x{n}, call {call}",
                    std::any::type_name::<F<D, C>>()
                );
                assert_eq!(out, expected, "{label}");
                let Some(PanelRoute::Panels {
                    concurrent: true,
                    base_products,
                    ..
                }) = route
                else {
                    panic!("{label}: {route:?}");
                };
                #[cfg(feature = "simd")]
                if split_order.is_some() && (m, k, n) == (order, order, order) {
                    assert!(_observed.base_row_tasks().is_some(), "{label}");
                }
                // Each call describes its products, their storage, tasks and
                // observations in short vectors, whose lengths depend on the
                // number of products and not on the shape. No single one
                // reaches the smallest operand packed to a byte per entry.
                let metadata = (METADATA_PER_PRODUCT * base_products) as u64;
                let operand = (k * m.min(n)) as u64;
                if call > 1 && (bytes > metadata || largest >= operand) {
                    failures.push(format!(
                        "{label}: {bytes} bytes of {metadata}, largest {largest} of {operand}"
                    ));
                }
            }

            let mut public = PanelWorkspace::new();
            public.set_algorithm(Some(algorithm));
            let mut actual = FieldMatrix::zeros(m, n);
            pool.install(|| {
                panel_gemm(
                    &F::<D, C>::one(),
                    &a,
                    &b,
                    &F::<D, C>::zero(),
                    &mut actual.submat_mut(.., ..),
                    &mut public,
                );
            });
            assert_eq!(actual, expected);
        }
        drop(pool);
        for worker in workers {
            worker.join().unwrap();
        }
    }

    /// Products after the first of a shape allocate no plane, transpose or
    /// packing buffer on any worker. `evaluation_bytes` is the operand size
    /// from which the pool evaluates the operands.
    pub(super) fn keeps_its_storage(evaluation_bytes: NonZeroUsize) {
        // Keep the reference products' scratch off the workers.
        install_bound(0);
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_recursive_grain(Extent::Exactly(NonZeroUsize::MIN))
                .with_min_transform_bytes(Extent::Exactly(evaluation_bytes)),
        );
        type P62 = Fp<{ (1 << 62) - 57 }>;
        struct Dense<B>(std::marker::PhantomData<B>);
        impl ConstQuotientConfig<3> for Dense<P62> {
            type BaseField = P62;
            const MODULUS: [P62; 3] = [Fp::new(2), Fp::new(3), Fp::new(4)];
        }
        impl ConstQuotientConfig<2> for Dense<P62> {
            type BaseField = P62;
            const MODULUS: [P62; 2] = [Fp::new(2), Fp::new(3)];
        }
        let wide = |x: u64| P62::new(x.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 2);
        let small = |x: u64| Fp::<7>::new(x % 7);
        let ternary = |x: u64| Fp::<3>::new(x % 3);
        // Three products split their rows from four chunks on, each of the
        // rows whose product with the right operand's entries fills L2.
        let l2 = tuning::host_caches().l2;
        let split = (64_usize..)
            .step_by(64)
            .find(|n| 4 * l2.div_ceil(n * n) <= 3 * n)
            .unwrap();
        let mut failures = Vec::new();
        let karatsuba = PanelAlgorithm::Karatsuba;
        let evaluation = PanelAlgorithm::EvaluationInterpolation;
        check::<2, carriers::Gf49A>(routes, small, karatsuba, Some(split), &mut failures);
        check::<2, Dense<P62>>(routes, wide, karatsuba, None, &mut failures);
        check::<3, carriers::Gf343>(routes, small, karatsuba, None, &mut failures);
        check::<5, carriers::Gf243>(routes, ternary, karatsuba, None, &mut failures);
        check::<3, Dense<P62>>(routes, wide, evaluation, None, &mut failures);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}

/// An elimination lends its parts to every prime product it reaches: through
/// the base products of a tower whose base is an extension, and through the
/// concurrent base-product batch of a pool.
mod elimination_loans {
    use super::*;
    use gf2_core::field::panel_gemm::{
        fused_panel_route, panel_route, unlent_prime_gemm_calls, PanelRoute,
    };

    pub(super) fn dense<F: ConstField>(n: usize, entry: impl Fn(u64) -> F) -> FieldMatrix<F> {
        let mut a = FieldMatrix::new(n, n, F::zero());
        for i in 0..n {
            for j in 0..n {
                let x = ((i << 16 | j) as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                a.set(i, j, entry(x ^ x >> 31));
            }
        }
        a
    }

    fn concurrent(route: PanelRoute) -> bool {
        matches!(
            route,
            PanelRoute::Panels {
                concurrent: true,
                ..
            }
        )
    }

    type Outcome<F> = (
        gf2_core::Ple<FieldMatrix<F>>,
        (FieldMatrix<F>, usize),
        Option<FieldMatrix<F>>,
        Option<gf2_core::field::FieldVec<F>>,
        Vec<FieldMatrix<F>>,
    );

    /// PLE, RREF, inverse, solve, batch solve and RREF with transform of
    /// `a`, and every public triangular entry on the unit triangles of `a`.
    fn eliminate<F: FiniteField>(a: &FieldMatrix<F>) -> Outcome<F> {
        use gf2_core::field::matrix::{MatView, MatViewMut};
        use gf2_core::reference::{
            trmm_lower, trmm_upper, trsm_lower, trsm_lower_blocked, trsm_upper, trsm_upper_blocked,
            trtri_lower, trtri_upper, trtrm,
        };

        let n = a.rows();
        let zero = a.get(0, 0).zero_like();
        let (mut upper, mut lower) = (a.clone(), a.clone());
        for i in 0..n {
            upper.set(i, i, zero.one_like());
            lower.set(i, i, zero.one_like());
            for j in 0..i {
                upper.set(i, j, zero.clone());
                lower.set(j, i, zero.clone());
            }
        }
        let apply = |t: &FieldMatrix<F>, op: &dyn Fn(MatView<'_, F>, MatViewMut<'_, F>)| {
            let mut b = a.clone();
            op(t.submat(.., ..), b.submat_mut(.., ..));
            b
        };
        let mut derived = vec![
            apply(&upper, &|t, b| trsm_upper(PANELS, t, b)),
            apply(&lower, &|t, b| trsm_lower(PANELS, t, b)),
            apply(&upper, &|t, b| trsm_upper_blocked(PANELS, t, b, n / 4)),
            apply(&lower, &|t, b| trsm_lower_blocked(PANELS, t, b, n / 4)),
            apply(&upper, &|t, b| trmm_upper(PANELS, t, b)),
            apply(&lower, &|t, b| trmm_lower(PANELS, t, b)),
        ];
        let mut inverse = upper.clone();
        trtri_upper(PANELS, inverse.submat_mut(.., ..));
        derived.push(inverse);
        let mut inverse = lower.clone();
        trtri_lower(PANELS, inverse.submat_mut(.., ..));
        derived.push(inverse);
        trtrm(PANELS, lower.submat_mut(.., ..), upper.submat(.., ..));
        derived.push(lower);
        let forced = PANELS.on(a);
        let (rref, transform) = forced.rref_with_transform();
        derived.extend([rref, transform]);
        derived.extend(forced.solve_batch(a));
        let rhs = gf2_core::field::FieldVec::zeros_from(n, &zero);
        (
            forced.ple(),
            forced.rref(),
            forced.inv(),
            forced.solve(&rhs),
            derived,
        )
    }

    /// The unlent prime products of a cold and a warm elimination of `a` on
    /// `workers` threads, with its outcome and whether the Schur product over
    /// `tower_fields::Fq2Small` at half the order takes the concurrent batch.
    fn unlent_products<F: FiniteField>(
        workers: usize,
        a: &FieldMatrix<F>,
    ) -> (usize, Outcome<F>, bool) {
        let half = a.rows() / 2;
        let sample = tower_fields::Fq2Small::one();
        let run = || {
            let batch = concurrent(panel_route(
                &sample,
                half,
                half,
                half,
                PanelThreshold::Structural,
            )) && concurrent(fused_panel_route(
                &sample,
                half,
                half,
                half,
                PanelThreshold::Structural,
            ));
            release_thread_scratch();
            let cold = eliminate(a);
            let warm = eliminate(a);
            assert!(cold == warm);
            (warm, batch)
        };
        #[cfg(feature = "parallel")]
        {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap();
            let tally = || {
                pool.broadcast(|_| unlent_prime_gemm_calls())
                    .iter()
                    .sum::<usize>()
            };
            let before = tally();
            let (outcome, batch) = pool.install(run);
            (tally() - before, outcome, batch)
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = workers;
            let before = unlent_prime_gemm_calls();
            let (outcome, batch) = run();
            (unlent_prime_gemm_calls() - before, outcome, batch)
        }
    }

    /// Every elimination of `a` lends all its prime products on one and six
    /// workers, with equal outcomes.
    fn check<F: FiniteField>(name: &str, a: &FieldMatrix<F>) {
        let mut expected = None;
        for workers in [1, 6] {
            let (unlent, outcome, batch) = unlent_products(workers, a);
            assert_eq!(
                batch,
                cfg!(feature = "parallel") && workers > 1,
                "{workers} workers"
            );
            assert_eq!(unlent, 0, "{name} on {workers} workers");
            assert!(
                *expected.get_or_insert(outcome.clone()) == outcome,
                "{name}"
            );
        }
    }

    pub(super) fn lends_every_prime_product() {
        install_bound(usize::MAX);
        let n = 128;
        let fp = |x: u64| Fp::<7>::new(x % 7);
        check("F_251", &dense(n, |x| Fp::<251>::new(x % 251)));
        check("F_65521", &dense(n, |x| Fp::<65521>::new(x % 65521)));
        check("GF(2^8)", &dense(n, |x| Gf256::<Poly11d>::new(x as u8)));
        check(
            "GF(7^2)",
            &dense(n, |x| tower_fields::Fq2Small::new(fp(x), fp(x >> 8))),
        );
        check(
            "cubic quotient over F_251",
            &dense(n, |x| {
                Cubic251::new(std::array::from_fn(|i| Fp::new((x >> (8 * i)) % 251)))
            }),
        );
        sparse_rref_lends_its_batch_products();
        lone_quotient_axpy_draws_the_thread_scratch();
        // Its Schur products run over GF(7^2), whose products run over F_7.
        check(
            "GF(7^6) tower",
            &dense(n, |x| {
                tower_fields::fq6_from_flat(std::array::from_fn(|i| (x >> (8 * i)) % 7))
            }),
        );
    }

    /// Sparse RREF over a cubic quotient of F_251 runs the quotient's batch
    /// AXPY, whose F_251 products take the elimination's lent part.
    fn sparse_rref_lends_its_batch_products() {
        use gf2_core::field::sparse_matrix::SpFieldMatrix;

        let n = 96;
        let entries = (0..n).flat_map(|i| {
            (0..n).filter_map(move |j| {
                let x = ((i << 16 | j) as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                let x = x ^ x >> 31;
                (x.is_multiple_of(5) || i == j).then(|| {
                    let value =
                        Cubic251::new(std::array::from_fn(|k| Fp::new((x >> (8 * k)) % 251)));
                    (
                        i,
                        j,
                        if value.is_zero() {
                            Cubic251::one()
                        } else {
                            value
                        },
                    )
                })
            })
        });
        let a = SpFieldMatrix::from_coo(n, n, entries);
        let mut expected = None;
        for workers in [1, 6] {
            let run = || {
                release_thread_scratch();
                let cold = a.rref();
                assert!(cold == a.rref());
                cold
            };
            #[cfg(feature = "parallel")]
            let (unlent, rref) = {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap();
                let tally = || {
                    pool.broadcast(|_| unlent_prime_gemm_calls())
                        .iter()
                        .sum::<usize>()
                };
                let before = tally();
                let rref = pool.install(run);
                (tally() - before, rref)
            };
            #[cfg(not(feature = "parallel"))]
            let (unlent, rref) = {
                let before = unlent_prime_gemm_calls();
                let rref = run();
                (unlent_prime_gemm_calls() - before, rref)
            };
            assert_eq!(unlent, 0, "sparse RREF on {workers} workers");
            assert!(*expected.get_or_insert(rref.clone()) == rref);
        }
    }

    /// A batch AXPY outside an elimination lends no part: its F_251 product,
    /// when the hook runs one, draws the thread's prime GEMM scratch.
    fn lone_quotient_axpy_draws_the_thread_scratch() {
        let element = |x: u64| Cubic251::new(std::array::from_fn(|k| Fp::new((x >> k) % 251)));
        let x: Vec<_> = (0..96).map(|i| element(i * 77 + 5)).collect();
        let a = element(0x1234_5678);
        let mut y: Vec<_> = (0..96).map(|i| element(i * 31 + 1)).collect();
        let expected: Vec<_> = y.iter().zip(&x).map(|(y, x)| *y + a * *x).collect();
        let before = unlent_prime_gemm_calls();
        let ran = Cubic251::try_simd_axpy(gf2_core::reference::Routes::AUTOMATIC, &mut y, &a, &x);
        assert_eq!(unlent_prime_gemm_calls() - before, usize::from(ran));
        if ran {
            assert!(y == expected);
        }
    }
}

#[test]
fn view_hook_refused_byte_gathers_only_right() {
    use gf2_core::field::matrix::gemm_into_view_with_panel_threshold;
    use gf2_core::gf2m::{Gf2mByte, Gf2mWideConfig};
    struct Quartic;
    impl Gf2mWideConfig<1> for Quartic {
        const M: usize = 4;
        const MODULUS: [u64; 1] = [3];
    }
    type F = Gf2mByte<Quartic, Prohibit>;
    let a = FieldMatrix::new(4, 16, F::one());
    let b = FieldMatrix::new(16, 65, F::one());
    let mut out = FieldMatrix::new(4, 65, F::one());
    let mut product = || {
        gemm_into_view_with_panel_threshold(
            &a,
            &b,
            out.submat_mut(.., ..),
            PanelThreshold::Structural,
        )
    };
    product();
    let (_, requests) = count(product);
    assert_eq!(out, FieldMatrix::zeros(4, 65));
    assert_eq!((requests.allocations, requests.bytes), (1, 16 * 65));
}

fn check_horner<const P: u64>() {
    let mut a = FieldMatrix::<Fp<P>>::zeros(16, 16);
    for i in 0..16 {
        a.set(i, i, Fp::new(2));
    }
    let evaluate = |degree: usize| {
        let p = FieldPoly::new(vec![Fp::one(); degree + 1]);
        let _ = p.eval_at_matrix(&a);
        let (actual, requests) = count(|| p.eval_at_matrix(&a));
        let mut expected = FieldMatrix::<Fp<P>>::zeros(16, 16);
        for i in 0..16 {
            expected.set(i, i, Fp::new((2 << degree) - 1));
        }
        assert_eq!(actual, expected);
        (requests.allocations, requests.bytes)
    };
    assert_eq!(evaluate(0).0, 1);
    assert_eq!(evaluate(1), evaluate(3));
}

#[test]
fn view_hook_horner_without_whole_product() {
    check_horner::<{ (1u64 << 61) - 1 }>();
}

#[test]
fn view_hook_horner_with_whole_product() {
    check_horner::<7>();
}

#[test]
fn horner_returns_the_borrowed_panel_workspace() {
    install_bound(usize::MAX);
    on_serial_worker(|| {
        let n = 64;
        let a = FieldMatrix::<Cubic251>::identity(n);
        let p = FieldPoly::new(vec![Cubic251::zero(), Cubic251::zero(), Cubic251::one()]);
        let plane = n * n * size_of::<Fp<251>>();
        release_thread_scratch();
        assert_eq!(
            gemm_with_panel_threshold(&a, &a, PanelThreshold::Karatsuba),
            a
        );
        assert_retained_plane::<Fp<251>>(plane);
        assert_eq!(p.eval_at_matrix(&a), a);
        assert_retained_plane::<Fp<251>>(plane);
    });
}

#[test]
fn contiguous_overwrite_avoids_a_product_buffer() {
    use gf2_core::field::matrix::gemm_into_view_with_panel_threshold;
    type F = Fp<7>;
    install_bound(usize::MAX);
    on_serial_worker(|| {
        let (m, k, n) = (16, 16, 64);
        let a = FieldMatrix::new(m, k, F::one());
        let b = FieldMatrix::new(k, n, F::one());
        let measure = |pad: usize| {
            let mut out = FieldMatrix::new(m + 4, n + 2 * pad, F::new(5));
            let mut product = || {
                let mut outer = out.submat_mut(1..m + 3, ..);
                gemm_into_view_with_panel_threshold(
                    &a,
                    &b,
                    outer.submat_mut(1..m + 1, pad..pad + n),
                    PanelThreshold::Structural,
                );
            };
            product();
            let (_, requests) = count(product);
            for i in 0..m + 4 {
                for j in 0..n + 2 * pad {
                    let inside = (2..m + 2).contains(&i) && (pad..pad + n).contains(&j);
                    assert_eq!(out.get(i, j), F::new(if inside { k as u64 } else { 5 }));
                }
            }
            requests
        };
        let compact = measure(0);
        let padded = measure(1);
        assert_eq!(
            compact.bytes + (m * n * size_of::<F>()) as u64,
            padded.bytes
        );
        assert_eq!(compact.allocations + 1, padded.allocations);
    });
}

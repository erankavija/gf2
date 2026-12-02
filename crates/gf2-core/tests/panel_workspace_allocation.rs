//! Heap requests on repeated panel products and elimination calls.
use gf2_core::field::matrix::{gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{release_thread_scratch, PanelThreshold};
use gf2_core::field::ConstField;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};
use thread_allocations::{count, CountingAllocator};

#[path = "support/carrier_families.rs"]
mod carriers;
#[path = "support/core_tuning.rs"]
mod support;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn check<const D: usize, C: ConstQuotientConfig<D>>(threshold: PanelThreshold, retained: bool) {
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
fn check_elimination<R: Eq + std::fmt::Debug>(
    call: impl Fn() -> R,
    output_bytes: usize,
    temporary_count: usize,
    temporary_size: usize,
) {
    release_thread_scratch();
    let (cold, cold_requests) = count(&call);
    let (warm, warm_requests) = count(&call);
    assert_eq!(cold, warm);
    let temporary_bytes = temporary_count * temporary_size;
    assert!(warm_requests.bytes >= output_bytes as u64);
    assert!(
        warm_requests.bytes < (output_bytes + temporary_size) as u64,
        "warm {warm_requests:?}, outputs {output_bytes}, temporary size {temporary_size}"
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
    check_elimination(|| a.ple(), 2 * matrix, 1, matrix);
    check_elimination(|| a.solve(&rhs).unwrap(), matrix / n, 3, matrix);
    check_elimination(|| a.inv().unwrap(), matrix, 3, matrix);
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
        let factor = n * r * size_of::<F>();
        check_elimination(|| a.ple(), 2 * factor, 1, matrix);
        let rhs = gf2_core::field::FieldVec::zeros(n);
        check_elimination(
            || {
                assert!(a.solve(&rhs).is_none());
            },
            0,
            1,
            matrix,
        );
        check_elimination(|| a.rref(), matrix, 2, r * r * size_of::<F>());
    };
    #[cfg(feature = "parallel")]
    rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(check_cells);
    #[cfg(not(feature = "parallel"))]
    check_cells();
}

#[cfg(feature = "parallel")]
fn octic_on_worker() {
    let n = 64;
    type F = ConstQuotient<8, Gf7Octic>;
    let a = FieldMatrix::<F>::identity(n);
    let matrix = n * n * size_of::<F>();
    rayon::ThreadPoolBuilder::new()
        .num_threads(6)
        .build()
        .unwrap()
        .install(|| {
            check_elimination(|| a.ple(), 2 * matrix, 1, matrix);
        });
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

fn serial_products(bound: usize) {
    install_bound(bound);
    let check_both = || {
        check::<5, carriers::Gf243>(PanelThreshold::Karatsuba, bound == usize::MAX);
        check::<3, carriers::Gf343>(PanelThreshold::EvaluationInterpolation, bound == usize::MAX);
    };
    #[cfg(feature = "parallel")]
    rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(check_both);
    #[cfg(not(feature = "parallel"))]
    check_both();
}

support::fresh_tuning_test!(
    fitting_elimination_temporaries_allocate_once,
    {
        elimination_cells();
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

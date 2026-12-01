//! Heap requests on repeated serial panel products.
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

fn serial_products(bound: usize) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors
        .gemm
        .with_panel_workspace_retention_bytes(Some(bound));
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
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

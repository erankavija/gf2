use gf2_core::field::{panel_gemm::PanelAlgorithm, FiniteField};

pub fn concurrent<B: FiniteField>(
    degree: usize,
    algorithm: PanelAlgorithm,
    shape: (usize, usize, usize),
) -> bool {
    let (m, k, n) = shape;
    let has_grain = degree <= 2 || algorithm != PanelAlgorithm::Karatsuba || {
        let lanes = B::gemm_capability(m, k, n).lane_width.max(1);
        let l2 = gf2_core::tuning::host_caches().l2;
        let chunks = m.saturating_mul(n).saturating_mul(k.div_ceil(lanes));
        chunks >= (l2 / std::mem::size_of::<B>().max(1)).max(1)
    };
    #[cfg(feature = "parallel")]
    let multiple_workers = rayon::current_num_threads() > 1;
    #[cfg(not(feature = "parallel"))]
    let multiple_workers = false;
    multiple_workers && B::CONCURRENT_PANEL_PRODUCTS.is_some() && degree > 1 && has_grain
}

#[cfg(feature = "parallel")]
pub fn each_pool(check: impl Fn() + Send + Sync) {
    for workers in [1, 2, 3, 6] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(&check);
    }
    check();
}

pub fn install_wide(route: gf2_core::tuning::MontgomeryGemmRoute) {
    use gf2_core::tuning::{self, CoreSelectors, CoreTuning, MontgomeryGemm};
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_montgomery(MontgomeryGemm {
        route,
        digit_width: 21.try_into().ok(),
        ..Default::default()
    });
    tuning::install(crate::support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

use gf2_core::field::{panel_gemm::PanelAlgorithm, FiniteField};

pub fn concurrent<B: FiniteField>(degree: usize, algorithm: PanelAlgorithm) -> bool {
    #[cfg(feature = "parallel")]
    let multiple_workers = rayon::current_num_threads() > 1;
    #[cfg(not(feature = "parallel"))]
    let multiple_workers = false;
    multiple_workers
        && B::CONCURRENT_PANEL_PRODUCTS.is_some()
        && (degree == 2 || (degree > 1 && algorithm == PanelAlgorithm::EvaluationInterpolation))
}

#[cfg(feature = "parallel")]
pub fn each_pool(check: impl Fn() + Send + Sync) {
    for workers in [1, 2, 3, 6, 0] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(&check);
    }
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

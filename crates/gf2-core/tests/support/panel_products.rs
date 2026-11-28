use gf2_core::field::{panel_gemm::PanelAlgorithm, FiniteField};

pub fn concurrent<B: FiniteField>(degree: usize, algorithm: PanelAlgorithm) -> bool {
    #[cfg(feature = "parallel")]
    {
        B::CONCURRENT_PANEL_PRODUCTS.is_some()
            && rayon::current_num_threads() > 1
            && (degree == 2 || (degree > 1 && algorithm == PanelAlgorithm::EvaluationInterpolation))
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = (degree, algorithm);
        false
    }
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

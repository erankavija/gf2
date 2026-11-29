//! x86/x86-64 CPU feature detection owned by `gf2-kernels-simd`.

pub use gf2_kernels_simd::cpu_features::{has_avx2, has_avx512f, has_bmi2, has_pclmulqdq};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_queries_preserve_host_detection() {
        assert_eq!(has_avx2(), is_x86_feature_detected!("avx2"));
        assert_eq!(has_pclmulqdq(), is_x86_feature_detected!("pclmulqdq"));
        assert_eq!(has_bmi2(), is_x86_feature_detected!("bmi2"));
        #[cfg(target_arch = "x86_64")]
        assert_eq!(has_avx512f(), is_x86_feature_detected!("avx512f"));
        #[cfg(target_arch = "x86")]
        assert!(!has_avx512f());
    }
}

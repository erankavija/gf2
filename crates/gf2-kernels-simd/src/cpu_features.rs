//! Runtime x86_64 CPU feature queries, independent of dispatch preferences.

/// Checks if AVX2 is available on the current CPU.
pub fn has_avx2() -> bool {
    is_x86_feature_detected!("avx2")
}

/// Checks if AVX-512F is available on the current CPU.
pub fn has_avx512f() -> bool {
    is_x86_feature_detected!("avx512f")
}

/// Checks if PCLMULQDQ is available on the current CPU.
pub fn has_pclmulqdq() -> bool {
    is_x86_feature_detected!("pclmulqdq")
}

/// Checks if BMI2 is available on the current CPU.
pub fn has_bmi2() -> bool {
    is_x86_feature_detected!("bmi2")
}

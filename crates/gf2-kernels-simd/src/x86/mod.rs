use crate::LogicalFns;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod avx2;

pub(crate) mod bch_encode;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod bipedal_avx2;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod bipedal_avx2_packed5;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod bipedal_avx2_packed7;
pub(crate) mod clmul;
pub(crate) mod fp65537;
pub(crate) mod fp_generic;
pub(crate) mod fp_medium;
pub(crate) mod fp_medium_f64;
pub(crate) mod fp_medium_ple;
pub(crate) mod fp_small;
pub(crate) mod fp_small_f32;
pub(crate) mod fp_small_panel;
pub(crate) mod fp_small_ple;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod gf256_region;
pub(crate) mod gf2m_batch;
pub(crate) mod gf2m_common;
pub(crate) mod gf2m_gemm;
pub(crate) mod gf2m_wide;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod ldpc_lanes;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod ldpc_layered;
pub(crate) mod ldpc_qc;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod ldpc_signs;
pub(crate) mod mersenne;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod popcount;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) mod shift_funnel;
pub(crate) mod transpose;

/// A bit-op bundle's host check and constructor.
type Bundle = (fn() -> bool, fn() -> LogicalFns);

/// The bit-op bundles compiled for the target, widest first; [`detect_x86`]
/// takes the first the host supports.
pub(crate) const BUNDLES: [Bundle; 1] = [(crate::cpu_features::has_avx2, avx2::fns)];

/// The narrowest `vector_words` over [`BUNDLES`].
pub(crate) const MIN_VECTOR_WORDS: usize = avx2::VECTOR_WORDS;

#[allow(dead_code)]
pub(crate) fn detect_x86() -> Option<LogicalFns> {
    BUNDLES
        .iter()
        .find(|(supported, _)| supported())
        .map(|(_, fns)| fns())
}

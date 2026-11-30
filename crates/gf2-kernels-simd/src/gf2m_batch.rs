//! SIMD batch element-wise multiply/square kernel for GF(2^m) at m ∈ {8, 16,
//! 32}. The YMM lane runs two 64×64 carry-less multiplies per VPCLMULQDQ, for
//! the multiply and for each Barrett reduce step (`q = c_high * mu`,
//! `r = product XOR q * P`). Inputs and outputs are `u64` slices of canonical
//! field elements (each `< 2^m`). [`detect`] returns `None` without AVX2 and
//! VPCLMULQDQ, and callers fall back to per-element
//! [`crate::gf2m::Gf2mFns::clmul_barrett_fn`] dispatch.

/// Kernel signature: in-place batch element-wise multiply.
///
/// Computes `out[i] = a[i] * b[i] mod P(x)` for `i ∈ 0..len`. All slices must
/// have the same length. Each input element must already be reduced
/// (< 2^m); output elements are reduced.
pub type Gf2mBatchMulFn =
    fn(a: &[u64], b: &[u64], out: &mut [u64], mu: u64, modulus: u64, degree: u32);

/// Kernel signature: in-place batch element-wise square.
///
/// Computes `out[i] = a[i] * a[i] mod P(x)` for `i ∈ 0..len`. Slices must have
/// equal length. Each input element must already be reduced (< 2^m); output
/// elements are reduced.
pub type Gf2mBatchSquareFn = fn(a: &[u64], out: &mut [u64], mu: u64, modulus: u64, degree: u32);

/// Bundle of dispatched batch element-wise GF(2^m) kernels.
#[derive(Copy, Clone)]
pub struct Gf2mBatchFns {
    /// Element-wise batch multiply with Barrett reduction.
    pub mul_fn: Gf2mBatchMulFn,
    /// Element-wise batch square with Barrett reduction.
    pub square_fn: Gf2mBatchSquareFn,
    /// Lane tag of the published kernels.
    pub name: &'static str,
}

/// Detect and return the best available batch GF(2^m) multiply/square bundle.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks the
/// `avx2 + vpclmulqdq` feature pair. Callers receiving `None` must fall back
/// to per-element dispatch.
pub fn detect() -> Option<Gf2mBatchFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<Gf2mBatchFns> {
    use std::arch::is_x86_feature_detected;

    if is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("vpclmulqdq")
        && is_x86_feature_detected!("pclmulqdq")
        && is_x86_feature_detected!("sse4.1")
    {
        return Some(Gf2mBatchFns {
            mul_fn: gf2m_batch_mul_ymm_unroll4_safe,
            square_fn: gf2m_batch_square_ymm_unroll4_safe,
            name: "avx2+vpclmulqdq-ymm-unroll4",
        });
    }

    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn gf2m_batch_mul_ymm_unroll4_safe(
    a: &[u64],
    b: &[u64],
    out: &mut [u64],
    mu: u64,
    modulus: u64,
    degree: u32,
) {
    // SAFETY: `detect_x86` only returns this pointer when AVX2, VPCLMULQDQ,
    // PCLMULQDQ, and SSE4.1 are available.
    unsafe { crate::x86::gf2m_batch::gf2m_batch_mul_ymm_unroll4(a, b, out, mu, modulus, degree) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn gf2m_batch_square_ymm_unroll4_safe(
    a: &[u64],
    out: &mut [u64],
    mu: u64,
    modulus: u64,
    degree: u32,
) {
    // SAFETY: same as `gf2m_batch_mul_ymm_unroll4_safe`.
    unsafe { crate::x86::gf2m_batch::gf2m_batch_square_ymm_unroll4(a, out, mu, modulus, degree) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_returns_some_on_avx2_vpclmulqdq_host() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("vpclmulqdq")
                && is_x86_feature_detected!("pclmulqdq")
                && is_x86_feature_detected!("sse4.1")
            {
                assert!(
                    fns.is_some(),
                    "expected AVX2+VPCLMULQDQ batch kernel on this host"
                );
            }
        }
    }
}

//! SIMD batch kernels for Mersenne-prime arithmetic in the `M31 = 2^31 - 1`
//! prime field: AVX2 kernels over 8 lanes of packed `u32`, reducing through
//! `2^31 ≡ 1 (mod M31)`. [`detect`] returns safe function-pointer wrappers in
//! [`MersenneFns`], or `None` without AVX2.

/// Lane-wise batch multiply for `Fp<2^31 - 1>`.
///
/// Computes `out[i] = a[i] * b[i] mod (2^31 - 1)` for all `i < a.len()`.
/// Input values must already be canonical (`< 2^31 - 1`).
///
/// # Panics
/// Panics if the slices have different lengths.
pub type M31BatchMulFn = fn(&[u32], &[u32], &mut [u32]);

/// Lane-wise batch multiply-and-accumulate for `Fp<2^31 - 1>`.
///
/// Computes `acc[i] = (acc[i] + a[i] * b[i]) mod (2^31 - 1)`.
/// Inputs and accumulator must be canonical.
///
/// # Panics
/// Panics if the slices have different lengths.
pub type M31BatchMulAddFn = fn(&[u32], &[u32], &mut [u32]);

/// Batch dot product over `Fp<2^31 - 1>`.
///
/// Returns `sum_i (a[i] * b[i]) mod (2^31 - 1)` as a canonical `u32`.
/// Inputs must be canonical.
///
/// # Panics
/// Panics if `a.len() != b.len()`.
pub type M31BatchDotFn = fn(&[u32], &[u32]) -> u32;

/// Packed columns per AVX2 vector in the Mersenne31 product.
pub const M31_GEMM_STRIP: usize = (256 / u32::BITS) as usize;
/// Smallest row block that shares right-hand vector loads in the Mersenne31 product.
pub const M31_GEMM_ROWS: usize = 2;
/// Products accumulated in an unsigned lane before each Mersenne fold.
pub const M31_GEMM_FOLD_GROUP: usize = 4;
/// Maximum slab depth, including a possible final partial group.
pub const M31_GEMM_MAX_DEPTH: usize = ((1 << 30) - 1) * M31_GEMM_FOLD_GROUP + 3;

/// Adds a Mersenne31 slab product to a packed output strip.
///
/// The right slice holds one full strip per inner index. The accumulator
/// holds one full strip per left row. The left slice starts at the slab's
/// first coefficient and successive rows begin at multiples of the stride.
/// All residues must already be canonical. Invalid residues yield unspecified
/// mathematical results. Work is linear in the slab depth times the number
/// of left rows.
///
/// # Panics
///
/// Panics for incomplete strips, an excessive depth, or a left stride or
/// extent too small for a nonempty product.
pub type M31GemmSlabFn = fn(&[u32], usize, &[u32], &mut [u32]);

/// Bundle of Mersenne-prime SIMD batch operations.
///
/// Populated at runtime by [`detect`] when AVX2 is available.
#[derive(Copy, Clone)]
pub struct MersenneFns {
    /// Lane-wise batch multiply for `M31 = 2^31 - 1`.
    pub m31_batch_mul_fn: M31BatchMulFn,
    /// Lane-wise batch multiply-and-accumulate for `M31`.
    pub m31_batch_mul_add_fn: M31BatchMulAddFn,
    /// Batch dot product reduced to scalar for `M31`.
    pub m31_batch_dot_fn: M31BatchDotFn,
    /// Packed strip update with unchecked residue values.
    pub m31_gemm_slab_unchecked_fn: M31GemmSlabFn,
}

/// Detect and return the best available Mersenne SIMD function bundle.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks AVX2.
pub fn detect() -> Option<MersenneFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<MersenneFns> {
    use std::arch::is_x86_feature_detected;
    if is_x86_feature_detected!("avx2") {
        Some(MersenneFns {
            m31_batch_mul_fn: m31_batch_mul_safe,
            m31_batch_mul_add_fn: m31_batch_mul_add_safe,
            m31_batch_dot_fn: m31_batch_dot_safe,
            m31_gemm_slab_unchecked_fn: m31_gemm_slab_unchecked,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn m31_gemm_slab_unchecked(a: &[u32], stride: usize, b: &[u32], acc: &mut [u32]) {
    // SAFETY: the detected bundle requires AVX2. The leaf checks all extents.
    unsafe { crate::x86::mersenne::m31_gemm_slab(a, stride, b, acc) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn m31_batch_mul_safe(a: &[u32], b: &[u32], out: &mut [u32]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::mersenne::mersenne31_batch_mul(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn m31_batch_mul_add_safe(a: &[u32], b: &[u32], acc: &mut [u32]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::mersenne::mersenne31_batch_mul_add(a, b, acc) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn m31_batch_dot_safe(a: &[u32], b: &[u32]) -> u32 {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::mersenne::mersenne31_batch_dot(a, b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P31: u32 = (1u32 << 31) - 1;

    #[test]
    fn batch_field_properties() {
        let f = crate::contract::require_detected("mersenne::detect()", detect());
        // The M31 bundle exposes addition through its multiply-accumulate.
        let add_scaled = |a: &[u32], b: &[u32], scale, out: &mut [u32]| {
            out.copy_from_slice(a);
            (f.m31_batch_mul_add_fn)(b, &vec![scale; a.len()], out);
        };
        crate::prime_batch_tests::check_field(
            u64::from(P31),
            1,
            8,
            &|a, b, out| add_scaled(a, b, 1, out),
            &|a, b, out| add_scaled(a, b, P31 - 1, out),
            &f.m31_batch_mul_fn,
        );
    }

    #[test]
    fn detect_returns_some_on_avx2() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("avx2") {
                assert!(fns.is_some());
            }
        }
    }

    #[test]
    fn safe_wrapper_matches_scalar_batch_dot() {
        let fns = crate::contract::require_detected("mersenne::detect()", detect());
        for &len in &[0usize, 1, 7, 8, 100, 1024] {
            let a: Vec<u32> = (0..len as u32).map(|i| (i * 17) % P31).collect();
            let b: Vec<u32> = (0..len as u32).map(|i| (i * 23 + 5) % P31).collect();
            let got = (fns.m31_batch_dot_fn)(&a, &b);
            let mut expected: u64 = 0;
            for i in 0..len {
                expected = (expected + (a[i] as u64 * b[i] as u64) % P31 as u64) % P31 as u64;
            }
            assert_eq!(got as u64, expected, "len={len}");
        }
    }
}

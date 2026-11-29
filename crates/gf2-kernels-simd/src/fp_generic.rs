//! Generic AVX2 batch kernels for Montgomery-stored `Fp<P>` values: a safe
//! function-pointer bundle for Montgomery-form primes with `P <= 2^63`, where
//! add/sub are lane-wise modular corrections and mul is a 4-lane AVX2
//! Montgomery REDC.

/// Lane-wise batch multiply for Montgomery-form `Fp<P>` storage words.
///
/// Computes `out[i] = REDC(a[i] * b[i])` for all elements. Inputs must be
/// internal Montgomery residues in `[0, modulus)`.
pub type FpGenericBatchMulFn = fn(&[u64], &[u64], u64, u64, &mut [u64]);

/// Lane-wise batch addition for Montgomery-form `Fp<P>` storage words.
pub type FpGenericBatchAddFn = fn(&[u64], &[u64], u64, &mut [u64]);

/// Lane-wise batch subtraction for Montgomery-form `Fp<P>` storage words.
pub type FpGenericBatchSubFn = fn(&[u64], &[u64], u64, &mut [u64]);

/// Bundle of generic Montgomery SIMD batch operations.
#[derive(Copy, Clone)]
pub struct FpGenericFns {
    /// Lane-wise Montgomery multiply.
    pub batch_mul_fn: FpGenericBatchMulFn,
    /// Lane-wise modular add.
    pub batch_add_fn: FpGenericBatchAddFn,
    /// Lane-wise modular subtract.
    pub batch_sub_fn: FpGenericBatchSubFn,
}

/// Detect and return the best available generic Montgomery SIMD bundle.
pub fn detect() -> Option<FpGenericFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<FpGenericFns> {
    use std::arch::is_x86_feature_detected;
    if is_x86_feature_detected!("avx2") {
        Some(FpGenericFns {
            batch_mul_fn: batch_mul_safe,
            batch_add_fn: batch_add_safe,
            batch_sub_fn: batch_sub_safe,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_mul_safe(a: &[u64], b: &[u64], modulus: u64, p_inv: u64, out: &mut [u64]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_generic::fp_montgomery_batch_mul(a, b, modulus, p_inv, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_add_safe(a: &[u64], b: &[u64], modulus: u64, out: &mut [u64]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_generic::fp_montgomery_batch_add(a, b, modulus, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_sub_safe(a: &[u64], b: &[u64], modulus: u64, out: &mut [u64]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_generic::fp_montgomery_batch_sub(a, b, modulus, out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 2_147_483_629; // 2^31 - 19, prime and Montgomery-stored in gf2-core.

    #[test]
    fn batch_field_properties() {
        let f = crate::contract::require_detected("fp_generic::detect()", detect());
        for p in [P, (1u64 << 63) - 25] {
            let unit = ((1u128 << 64) % u128::from(p)) as u64;
            let p_inv = crate::prime_batch_tests::montgomery_neg_inv(p);
            crate::prime_batch_tests::check_field(
                p,
                unit,
                4,
                &|a, b, out| (f.batch_add_fn)(a, b, p, out),
                &|a, b, out| (f.batch_sub_fn)(a, b, p, out),
                &|a, b, out| (f.batch_mul_fn)(a, b, p, p_inv, out),
            );
        }
    }
}

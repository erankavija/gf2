//! Horizontal min-sum and max-abs operations over LLR slices for soft-decision
//! decoding. An LLR is `log(P(bit=0) / P(bit=1))`: positive means bit 0 is more
//! likely.

/// LLR operation function bundle for f32.
pub struct LlrFnsF32 {
    /// Compute sign-preserving horizontal minimum: sign_product * min(|inputs|),
    /// under the sign rule of `docs/reference/ldpc-decoder-numerical-contract.md`
    /// (an input counts as positive when `x >= 0.0`, so both zeros are positive).
    pub minsum_fn: fn(&[f32]) -> f32,
    /// Compute maximum of absolute values.
    pub maxabs_fn: fn(&[f32]) -> f32,
}

/// LLR operation function bundle for f64.
pub struct LlrFnsF64 {
    /// Compute sign-preserving horizontal minimum: sign_product * min(|inputs|),
    /// under the sign rule of `docs/reference/ldpc-decoder-numerical-contract.md`
    /// (an input counts as positive when `x >= 0.0`, so both zeros are positive).
    pub minsum_fn: fn(&[f64]) -> f64,
    /// Compute maximum of absolute values.
    pub maxabs_fn: fn(&[f64]) -> f64,
}

pub type LlrFns = LlrFnsF32;

/// Detect and return the best available f32 LLR function bundle.
pub fn detect_f32() -> Option<LlrFnsF32> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86_f32();
    }
    #[allow(unreachable_code)]
    None
}

/// Detect and return the best available f64 LLR function bundle.
pub fn detect_f64() -> Option<LlrFnsF64> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86_f64();
    }
    #[allow(unreachable_code)]
    None
}

/// Same as [`detect_f32`].
pub fn detect() -> Option<LlrFns> {
    detect_f32()
}

/// Number of f32 lanes in one AVX2 batch vector.
pub const AVX2_F32_LANES: usize = 8;

/// Access to the f32 batch kernels after runtime AVX2 detection.
#[doc(hidden)]
pub struct Avx2F32Batch(());

impl Avx2F32Batch {
    /// Returns access to the batch kernels when AVX2 is available.
    #[inline]
    pub fn detect() -> Option<Self> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return Some(Self(()));
        }
        None
    }

    /// Saturates each lane through the supplied value conversions.
    ///
    /// # Panics
    ///
    /// Panics if `inputs` is nonempty and `max` is negative or NaN.
    #[inline]
    pub fn saturate<T: Copy>(
        self,
        inputs: &[T],
        max: f32,
        read: impl Fn(T) -> f32,
        write: impl Fn(f32) -> T,
    ) -> Vec<T> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            // SAFETY: this type is constructed only after successful detection.
            unsafe { saturate_f32_batch_avx2(inputs, max, read, write) }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            let _ = (inputs, max, read, write);
            unreachable!("AVX2 capability is unavailable on this architecture");
        }
    }

    /// Compares each lane with zero through the supplied value conversion.
    #[inline]
    pub fn hard_decision<T: Copy>(self, inputs: &[T], read: impl Fn(T) -> f32) -> Vec<bool> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            // SAFETY: this type is constructed only after successful detection.
            unsafe { hard_decision_f32_batch_avx2(inputs, read) }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            let _ = (inputs, read);
            unreachable!("AVX2 capability is unavailable on this architecture");
        }
    }
}

/// Attempts AVX2 saturation through safe value conversion at the slice boundary.
///
/// Returns `None` when AVX2 is unavailable.
/// # Panics
///
/// Panics on the AVX2 path if `inputs` is nonempty and `max` is negative or NaN.
#[doc(hidden)]
pub fn try_saturate_f32_batch<T: Copy>(
    inputs: &[T],
    max: f32,
    read: impl Fn(T) -> f32,
    write: impl Fn(f32) -> T,
) -> Option<Vec<T>> {
    Some(Avx2F32Batch::detect()?.saturate(inputs, max, read, write))
}

/// Attempts AVX2 ordered comparisons with zero through safe value conversion.
///
/// Returns `None` when AVX2 is unavailable.
#[doc(hidden)]
pub fn try_hard_decision_f32_batch<T: Copy>(
    inputs: &[T],
    read: impl Fn(T) -> f32,
) -> Option<Vec<bool>> {
    Some(Avx2F32Batch::detect()?.hard_decision(inputs, read))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use std::mem::MaybeUninit;

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

/// # Safety
/// Requires AVX2 CPU support.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn saturate_f32_batch_avx2<T: Copy>(
    inputs: &[T],
    max: f32,
    read: impl Fn(T) -> f32,
    write: impl Fn(f32) -> T,
) -> Vec<T> {
    if inputs.is_empty() {
        return Vec::new();
    }
    let min = -max;
    let _ = 0.0_f32.clamp(min, max);
    let v_min = _mm256_set1_ps(min);
    let v_max = _mm256_set1_ps(max);
    let (blocks, tail) = inputs.as_chunks::<AVX2_F32_LANES>();
    let mut out = Vec::with_capacity(inputs.len());
    let (out_blocks, out_tail) =
        out.spare_capacity_mut()[..inputs.len()].as_chunks_mut::<AVX2_F32_LANES>();
    for (block, destination) in blocks.iter().zip(out_blocks) {
        let mut lanes = block.map(&read);
        // SAFETY: the load covers exactly the eight local lanes.
        let values = unsafe { _mm256_loadu_ps(lanes.as_ptr()) };
        // MINPS/MAXPS choose the second operand for NaNs and equal zeros.
        let lower_clamped = _mm256_max_ps(v_min, values);
        let clamped = _mm256_min_ps(v_max, lower_clamped);
        // SAFETY: the store covers exactly the eight local lanes.
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), clamped) };
        *destination = lanes.map(|lane| MaybeUninit::new(write(lane)));
    }
    for (&value, destination) in tail.iter().zip(out_tail) {
        destination.write(write(read(value).clamp(min, max)));
    }
    // SAFETY: the vector's first inputs.len() slots are partitioned between
    // out_blocks and out_tail and every slot has now been initialized.
    unsafe { out.set_len(inputs.len()) };
    out
}

/// # Safety
/// Requires AVX2 CPU support.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn hard_decision_f32_batch_avx2<T: Copy>(
    inputs: &[T],
    read: impl Fn(T) -> f32,
) -> Vec<bool> {
    let zero = _mm256_setzero_ps();
    let (blocks, tail) = inputs.as_chunks::<AVX2_F32_LANES>();
    let mut out = Vec::with_capacity(inputs.len());
    let (out_blocks, out_tail) =
        out.spare_capacity_mut()[..inputs.len()].as_chunks_mut::<AVX2_F32_LANES>();
    for (block, destination) in blocks.iter().zip(out_blocks) {
        let lanes = block.map(&read);
        // SAFETY: the load covers exactly the eight local lanes.
        let values = unsafe { _mm256_loadu_ps(lanes.as_ptr()) };
        let negative = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_LT_OQ>(values, zero));
        let lo = _mm256_castsi256_si128(negative);
        let hi = _mm256_extracti128_si256::<1>(negative);
        let words = _mm_packs_epi32(lo, hi);
        let bytes = _mm_and_si128(_mm_packs_epi16(words, words), _mm_set1_epi8(1));
        // SAFETY: the unaligned store initializes all eight destination
        // bools to valid representations: each byte is zero or one.
        unsafe { _mm_storel_epi64(destination.as_mut_ptr().cast(), bytes) };
    }
    for (&value, destination) in tail.iter().zip(out_tail) {
        destination.write(read(value) < 0.0);
    }
    // SAFETY: the vector's first inputs.len() slots are partitioned between
    // out_blocks and out_tail and every slot has now been initialized.
    unsafe { out.set_len(inputs.len()) };
    out
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86_f32() -> Option<LlrFnsF32> {
    use std::arch::is_x86_feature_detected;

    if is_x86_feature_detected!("avx2") {
        Some(LlrFnsF32 {
            minsum_fn: minsum_avx2_f32_safe,
            maxabs_fn: maxabs_avx2_f32_safe,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86_f64() -> Option<LlrFnsF64> {
    use std::arch::is_x86_feature_detected;

    if is_x86_feature_detected!("avx2") {
        Some(LlrFnsF64 {
            minsum_fn: minsum_avx2_f64_safe,
            maxabs_fn: maxabs_avx2_f64_safe,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn minsum_avx2_f32_safe(inputs: &[f32]) -> f32 {
    // SAFETY: `detect_x86_f32` publishes this pointer only with AVX2.
    unsafe { minsum_avx2_f32(inputs) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn maxabs_avx2_f32_safe(inputs: &[f32]) -> f32 {
    // SAFETY: `detect_x86_f32` publishes this pointer only with AVX2.
    unsafe { maxabs_avx2_f32(inputs) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn minsum_avx2_f64_safe(inputs: &[f64]) -> f64 {
    // SAFETY: `detect_x86_f64` publishes this pointer only with AVX2.
    unsafe { minsum_avx2_f64(inputs) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn maxabs_avx2_f64_safe(inputs: &[f64]) -> f64 {
    // SAFETY: `detect_x86_f64` publishes this pointer only with AVX2.
    unsafe { maxabs_avx2_f64(inputs) }
}

/// Compute sign-preserving horizontal minimum using AVX2 (f32).
///
/// Returns: sign_product * min(|inputs|)
///
/// # Safety
/// Requires AVX2 CPU feature.
///
/// `inputs` is only read, through a reference that carries pointer validity,
/// and every load lies inside it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn minsum_avx2_f32(inputs: &[f32]) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    if inputs.is_empty() {
        return 0.0;
    }

    let n = inputs.len();

    // Sign mask: 0x80000000 in each lane (sign bit of f32)
    let sign_mask = _mm256_set1_ps(-0.0f32);

    let mut vec_min = _mm256_set1_ps(f32::INFINITY);
    let zero = _mm256_setzero_ps();
    let mut vec_sign = zero;

    let chunks = n / 8;
    for i in 0..chunks {
        let ptr = inputs.as_ptr().add(i * 8);
        let vals = _mm256_loadu_ps(ptr);

        let abs_vals = _mm256_andnot_ps(sign_mask, vals);
        // MINPS returns its second operand when either is NaN, so a NaN
        // magnitude is skipped as `f32::min` skips it.
        vec_min = _mm256_min_ps(abs_vals, vec_min);

        let negative = _mm256_cmp_ps::<_CMP_NGE_UQ>(vals, zero);
        vec_sign = _mm256_xor_ps(vec_sign, _mm256_and_ps(negative, sign_mask));
    }

    let mut temp = [0.0f32; 8];
    _mm256_storeu_ps(temp.as_mut_ptr(), vec_min);
    let mut min_abs = f32::INFINITY;
    for &val in &temp {
        min_abs = min_abs.min(val);
    }

    _mm256_storeu_ps(temp.as_mut_ptr(), vec_sign);
    let mut sign_product = 1.0f32;
    for &s in &temp {
        if s.to_bits() & 0x8000_0000 != 0 {
            sign_product = -sign_product;
        }
    }

    for &val in &inputs[chunks * 8..] {
        min_abs = min_abs.min(val.abs());
        if val.partial_cmp(&0.0).is_none_or(|order| order.is_lt()) {
            sign_product = -sign_product;
        }
    }

    sign_product * min_abs
}

/// Compute maximum absolute value using AVX2 (f32).
///
/// # Safety
/// Requires AVX2 CPU feature.
///
/// `inputs` is only read, through a reference that carries pointer validity,
/// and every load lies inside it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn maxabs_avx2_f32(inputs: &[f32]) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    if inputs.is_empty() {
        return 0.0;
    }

    let n = inputs.len();
    let sign_mask = _mm256_set1_ps(-0.0f32);
    let mut vec_max = _mm256_setzero_ps();

    let chunks = n / 8;
    for i in 0..chunks {
        let ptr = inputs.as_ptr().add(i * 8);
        let vals = _mm256_loadu_ps(ptr);
        let abs_vals = _mm256_andnot_ps(sign_mask, vals);
        vec_max = _mm256_max_ps(vec_max, abs_vals);
    }

    let mut temp = [0.0f32; 8];
    _mm256_storeu_ps(temp.as_mut_ptr(), vec_max);
    let mut max_val = 0.0f32;
    for &val in &temp {
        max_val = max_val.max(val);
    }

    for &val in &inputs[chunks * 8..] {
        max_val = max_val.max(val.abs());
    }

    max_val
}

/// Compute sign-preserving horizontal minimum using AVX2 (f64).
///
/// Returns: sign_product * min(|inputs|)
///
/// # Safety
/// Requires AVX2 CPU feature.
///
/// `inputs` is only read, through a reference that carries pointer validity,
/// and every load lies inside it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn minsum_avx2_f64(inputs: &[f64]) -> f64 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    if inputs.is_empty() {
        return 0.0;
    }

    let n = inputs.len();
    let sign_mask = _mm256_set1_pd(-0.0f64);
    let mut vec_min = _mm256_set1_pd(f64::INFINITY);
    let zero = _mm256_setzero_pd();
    let mut vec_sign = zero;

    let chunks = n / 4;
    for i in 0..chunks {
        let ptr = inputs.as_ptr().add(i * 4);
        let vals = _mm256_loadu_pd(ptr);
        let abs_vals = _mm256_andnot_pd(sign_mask, vals);
        // MINPD returns its second operand when either is NaN, so a NaN
        // magnitude is skipped as `f64::min` skips it.
        vec_min = _mm256_min_pd(abs_vals, vec_min);
        let negative = _mm256_cmp_pd::<_CMP_NGE_UQ>(vals, zero);
        vec_sign = _mm256_xor_pd(vec_sign, _mm256_and_pd(negative, sign_mask));
    }

    let mut temp = [0.0f64; 4];
    _mm256_storeu_pd(temp.as_mut_ptr(), vec_min);
    let mut min_abs = f64::INFINITY;
    for &val in &temp {
        min_abs = min_abs.min(val);
    }

    _mm256_storeu_pd(temp.as_mut_ptr(), vec_sign);
    let mut sign_product = 1.0f64;
    for &s in &temp {
        if s.to_bits() & 0x8000_0000_0000_0000 != 0 {
            sign_product = -sign_product;
        }
    }

    for &val in &inputs[chunks * 4..] {
        min_abs = min_abs.min(val.abs());
        if val.partial_cmp(&0.0).is_none_or(|order| order.is_lt()) {
            sign_product = -sign_product;
        }
    }

    sign_product * min_abs
}

/// Compute maximum absolute value using AVX2 (f64).
///
/// # Safety
/// Requires AVX2 CPU feature.
///
/// `inputs` is only read, through a reference that carries pointer validity,
/// and every load lies inside it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn maxabs_avx2_f64(inputs: &[f64]) -> f64 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    if inputs.is_empty() {
        return 0.0;
    }

    let n = inputs.len();
    let sign_mask = _mm256_set1_pd(-0.0f64);
    let mut vec_max = _mm256_setzero_pd();

    let chunks = n / 4;
    for i in 0..chunks {
        let ptr = inputs.as_ptr().add(i * 4);
        let vals = _mm256_loadu_pd(ptr);
        let abs_vals = _mm256_andnot_pd(sign_mask, vals);
        vec_max = _mm256_max_pd(vec_max, abs_vals);
    }

    let mut temp = [0.0f64; 4];
    _mm256_storeu_pd(temp.as_mut_ptr(), vec_max);
    let mut max_val = 0.0f64;
    for &val in &temp {
        max_val = max_val.max(val);
    }

    for &val in &inputs[chunks * 4..] {
        max_val = max_val.max(val.abs());
    }

    max_val
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The scalar reduction under the sign rule `val >= 0.0` of
    /// `docs/reference/ldpc-decoder-numerical-contract.md`.
    fn scalar_minsum(inputs: &[f32]) -> f32 {
        if inputs.is_empty() {
            return 0.0;
        }

        let mut min_abs = f32::INFINITY;
        let mut sign_product = 1.0f32;

        for &val in inputs {
            min_abs = min_abs.min(val.abs());
            if val.partial_cmp(&0.0).is_none_or(|order| order.is_lt()) {
                sign_product = -sign_product;
            }
        }

        sign_product * min_abs
    }

    fn scalar_minsum_f64(inputs: &[f64]) -> f64 {
        let narrowed: Vec<f32> = inputs.iter().map(|&val| val as f32).collect();
        f64::from(scalar_minsum(&narrowed))
    }

    /// Inputs of length `len` with a signed zero at `zero_at` among nonzero
    /// values of alternating sign, so the zero lands in a vector lane or in
    /// the remainder depending on `len` and `zero_at`; `zero_at >= len` places
    /// no zero.
    fn with_signed_zero(len: usize, zero_at: usize, zero: f32) -> Vec<f32> {
        (0..len)
            .map(|i| match i {
                _ if i == zero_at => zero,
                _ if i % 2 == 0 => (i + 1) as f32,
                _ => -((i + 1) as f32),
            })
            .collect()
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn minsum_follows_the_sign_and_magnitude_rules_in_lanes_and_remainder() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let f32_fns = detect_f32().unwrap();
        let f64_fns = detect_f64().unwrap();
        for len in [0usize, 1, 3, 4, 5, 7, 8, 9, 16, 17] {
            for zero_at in 0..len.max(1) {
                for zero in [0.0f32, -0.0] {
                    let inputs = with_signed_zero(len, zero_at, zero);
                    let wide: Vec<f64> = inputs.iter().map(|&val| f64::from(val)).collect();
                    assert_eq!(
                        (f32_fns.minsum_fn)(&inputs).to_bits(),
                        scalar_minsum(&inputs).to_bits(),
                        "f32 {inputs:?}"
                    );
                    assert_eq!(
                        (f64_fns.minsum_fn)(&wide).to_bits(),
                        scalar_minsum_f64(&wide).to_bits(),
                        "f64 {wide:?}"
                    );
                }
            }
            for nan_at in 0..len {
                let mut inputs = with_signed_zero(len, len, 0.0);
                inputs[nan_at] = f32::NAN;
                let wide: Vec<f64> = inputs.iter().map(|&val| f64::from(val)).collect();
                assert_eq!(
                    (f32_fns.minsum_fn)(&inputs).to_bits(),
                    scalar_minsum(&inputs).to_bits(),
                    "f32 {inputs:?}"
                );
                assert_eq!(
                    (f64_fns.minsum_fn)(&wide).to_bits(),
                    scalar_minsum_f64(&wide).to_bits(),
                    "f64 {wide:?}"
                );
            }
            let zeros: Vec<f32> = (0..len)
                .map(|i| if i % 3 == 0 { -0.0 } else { 0.0 })
                .collect();
            let wide: Vec<f64> = zeros.iter().map(|&val| f64::from(val)).collect();
            assert_eq!(
                (f32_fns.minsum_fn)(&zeros).to_bits(),
                scalar_minsum(&zeros).to_bits(),
                "f32 {zeros:?}"
            );
            assert_eq!(
                (f64_fns.minsum_fn)(&wide).to_bits(),
                scalar_minsum_f64(&wide).to_bits(),
                "f64 {wide:?}"
            );
        }
    }

    fn scalar_maxabs(inputs: &[f32]) -> f32 {
        inputs.iter().map(|x| x.abs()).fold(0.0f32, f32::max)
    }

    #[test]
    fn test_detection() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("avx2") {
                assert!(fns.is_some(), "AVX2 available but detection failed");
            } else {
                eprintln!("AVX2 not available, SIMD will use fallback");
            }
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_empty() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let result = (fns.minsum_fn)(&[]);
        assert_eq!(result, 0.0, "Empty input should return 0.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_single_positive() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![5.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Single positive value");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_single_negative() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![-3.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Single negative value");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_all_positive() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![1.0, 2.0, 3.0, 4.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "All positive: min=1.0, sign=+1");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_all_negative() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![-1.0, -2.0, -3.0, -4.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "All negative: 4 negatives → +1.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_mixed_signs() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![1.0, -2.0, 3.0, -4.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Mixed signs: 2 negatives → +1.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_odd_negatives() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![2.0, -3.0, 4.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Odd number of negatives → -2.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_large_vector() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        // More than 8 elements: AVX2 vector path plus remainder.
        let inputs: Vec<f32> = (1..=20)
            .map(|i| if i % 3 == 0 { -(i as f32) } else { i as f32 })
            .collect();
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Large vector (20 elements)");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_exact_8_elements() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![1.0, -2.0, 3.0, -4.0, 5.0, -6.0, 7.0, -8.0];
        let result = (fns.minsum_fn)(&inputs);
        let expected = scalar_minsum(&inputs);
        assert_eq!(result, expected, "Exactly 8 elements (one AVX2 vector)");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_maxabs_empty() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let result = (fns.maxabs_fn)(&[]);
        assert_eq!(result, 0.0, "Empty input should return 0.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_maxabs_single() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![-7.5];
        let result = (fns.maxabs_fn)(&inputs);
        let expected = scalar_maxabs(&inputs);
        assert_eq!(result, expected, "Single value: |-7.5| = 7.5");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_maxabs_multiple() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs = vec![1.0, -5.0, 3.0, -2.0];
        let result = (fns.maxabs_fn)(&inputs);
        let expected = scalar_maxabs(&inputs);
        assert_eq!(result, expected, "Max of [1.0, -5.0, 3.0, -2.0] = 5.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_maxabs_large_vector() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();
        let inputs: Vec<f32> = (1..=25)
            .map(|i| if i == 17 { 100.0 } else { i as f32 })
            .collect();
        let result = (fns.maxabs_fn)(&inputs);
        let expected = scalar_maxabs(&inputs);
        assert_eq!(result, expected, "Max should be 100.0");
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_minsum_vs_scalar_random() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();

        let test_cases = vec![
            vec![1.5, -2.3, 4.7, -0.8, 9.2],
            vec![-1.1, -2.2, -3.3, -4.4, -5.5, -6.6],
            vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9],
            (1..=30)
                .map(|i| (i as f32) * if i % 2 == 0 { -1.0 } else { 1.0 })
                .collect(),
        ];

        for inputs in test_cases {
            let result = (fns.minsum_fn)(&inputs);
            let expected = scalar_minsum(&inputs);
            assert!(
                (result - expected).abs() < 1e-6,
                "SIMD result {} differs from scalar {} for inputs {:?}",
                result,
                expected,
                inputs
            );
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_maxabs_vs_scalar_random() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);

        let fns = detect().unwrap();

        let test_cases = vec![
            vec![1.5, -2.3, 4.7, -0.8, 9.2],
            vec![-10.5, 3.2, -7.8, 2.1],
            (1..=15).map(|i| (i as f32) * 0.5).collect(),
        ];

        for inputs in test_cases {
            let result = (fns.maxabs_fn)(&inputs);
            let expected = scalar_maxabs(&inputs);
            assert!(
                (result - expected).abs() < 1e-6,
                "SIMD result {} differs from scalar {} for inputs {:?}",
                result,
                expected,
                inputs
            );
        }
    }
}

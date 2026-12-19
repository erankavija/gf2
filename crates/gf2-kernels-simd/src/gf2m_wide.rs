//! SIMD kernels for fixed-size multi-word carry-less multiplication: dispatch
//! for two-word dot products, the 4×4 schoolbook multiply of GF(2^256) operands, the 8×8 multiply of
//! the long product's basecase and the 9×9 multiply of GF(2^571) operands. The kernels produce the unreduced carry-less product;
//! the caller reduces. [`detect_wide`] prefers the AVX2 + VPCLMULQDQ YMM lane
//! (two products per instruction), then PCLMULQDQ + SSE4.1 (one product per
//! instruction), and returns `None` otherwise. No ZMM lane exists.

/// Kernel signature: computes the 8-limb carry-less product of two 4-limb
/// GF(2)-polynomial operands.
///
/// [`detect`] publishes a pointer only when the CPU supports the lane's
/// features, so a pointer from a populated [`ClmulWide256Fns`] is safe to
/// call.
pub type ClmulWide256Fn = fn(&[u64; 4], &[u64; 4], &mut [u64; 8]);

/// Kernel signature: computes the 16-limb carry-less product of two 8-limb
/// GF(2)-polynomial operands.
pub type ClmulWide512Fn = fn(&[u64; 8], &[u64; 8], &mut [u64; 16]);

/// Kernel signature: computes the 18-limb carry-less product of two 9-limb
/// GF(2)-polynomial operands.
pub type ClmulWide571Fn = fn(&[u64; 9], &[u64; 9], &mut [u64; 18]);

/// Bundle of dispatched carry-less multiply kernels for 4-limb operands.
#[derive(Copy, Clone)]
pub struct ClmulWide256Fns {
    /// 4×4 schoolbook carry-less multiply, writing the full 8-limb product.
    pub clmul: ClmulWide256Fn,
    /// Human-readable tag of the chosen lane: one of
    /// `"avx2+vpclmulqdq-ymm"`, `"pclmulqdq-scalar-xmm"`.
    pub name: &'static str,
}

/// Bundle of dispatched carry-less multiply kernels for 8-limb operands.
#[derive(Copy, Clone)]
pub struct ClmulWide512Fns {
    /// 8×8 schoolbook carry-less multiply, writing the full 16-limb product.
    pub clmul: ClmulWide512Fn,
    /// Human-readable tag of the chosen lane: one of
    /// `"avx2+vpclmulqdq-ymm"`, `"pclmulqdq-scalar-xmm"`.
    pub name: &'static str,
}

/// Bundle of dispatched carry-less multiply kernels for 9-limb GF(2^571)
/// operands.
#[derive(Copy, Clone)]
pub struct ClmulWide571Fns {
    /// 9×9 schoolbook carry-less multiply, writing the full 18-limb product.
    pub clmul: ClmulWide571Fn,
    /// Human-readable tag of the chosen lane: one of
    /// `"avx2+vpclmulqdq-ymm"`, `"pclmulqdq-scalar-xmm"`.
    pub name: &'static str,
}

/// XOR of unreduced 128-bit carry-less products in little-endian limb order.
///
/// Runs in linear time. Panics if the operand lengths differ.
pub type Dot128Fn = fn(&[[u64; 2]], &[[u64; 2]]) -> [u64; 4];

/// Bundle of all dispatched fixed-size wide GF(2^m) kernels.
#[derive(Copy, Clone)]
pub struct Gf2mWideFns {
    /// Accumulates a two-word dot product before reduction.
    pub dot128: Dot128Fn,
    /// GF(2^256) / 4-limb clmul kernel.
    pub wide256: ClmulWide256Fns,
    /// 8-limb clmul kernel.
    pub wide512: ClmulWide512Fns,
    /// GF(2^571) / 9-limb clmul kernel.
    pub wide571: ClmulWide571Fns,
    /// Human-readable tag of the chosen lane.
    pub name: &'static str,
}

/// Detect and return all available fixed-size wide carry-less multiply kernels.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks
/// PCLMULQDQ/SSE4.1 entirely.
pub fn detect_wide() -> Option<Gf2mWideFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86_wide();
    }
    #[allow(unreachable_code)]
    None
}

/// Detect and return the best available 4-limb carry-less multiply kernel.
///
/// [`detect_wide`] returns it together with the 9-limb kernel.
pub fn detect() -> Option<ClmulWide256Fns> {
    detect_wide().map(|fns| fns.wide256)
}

/// Detect and return the best available 9-limb GF(2^571) carry-less multiply
/// kernel.
pub fn detect_571() -> Option<ClmulWide571Fns> {
    detect_wide().map(|fns| fns.wide571)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86_wide() -> Option<Gf2mWideFns> {
    use std::arch::is_x86_feature_detected;

    if is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("vpclmulqdq")
        && is_x86_feature_detected!("sse4.1")
    {
        return Some(Gf2mWideFns {
            dot128: dot2_ymm_safe,
            wide256: ClmulWide256Fns {
                clmul: clmul_wide4_ymm_safe,
                name: "avx2+vpclmulqdq-ymm",
            },
            wide512: ClmulWide512Fns {
                clmul: clmul_wide8_ymm_safe,
                name: "avx2+vpclmulqdq-ymm",
            },
            wide571: ClmulWide571Fns {
                clmul: clmul_wide9_ymm_safe,
                name: "avx2+vpclmulqdq-ymm",
            },
            name: "avx2+vpclmulqdq-ymm",
        });
    }

    if crate::cpu_features::has_pclmulqdq() && is_x86_feature_detected!("sse4.1") {
        return Some(Gf2mWideFns {
            dot128: dot2_xmm_safe,
            wide256: ClmulWide256Fns {
                clmul: clmul_wide4_xmm_safe,
                name: "pclmulqdq-scalar-xmm",
            },
            wide512: ClmulWide512Fns {
                clmul: clmul_wide8_xmm_safe,
                name: "pclmulqdq-scalar-xmm",
            },
            wide571: ClmulWide571Fns {
                clmul: clmul_wide9_xmm_safe,
                name: "pclmulqdq-scalar-xmm",
            },
            name: "pclmulqdq-scalar-xmm",
        });
    }

    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide4_xmm_safe(a: &[u64; 4], b: &[u64; 4], out: &mut [u64; 8]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when PCLMULQDQ and
    // SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide4_xmm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide4_ymm_safe(a: &[u64; 4], b: &[u64; 4], out: &mut [u64; 8]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when AVX2,
    // VPCLMULQDQ, and SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide4_ymm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide8_xmm_safe(a: &[u64; 8], b: &[u64; 8], out: &mut [u64; 16]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when PCLMULQDQ and
    // SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide8_xmm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide8_ymm_safe(a: &[u64; 8], b: &[u64; 8], out: &mut [u64; 16]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when AVX2,
    // VPCLMULQDQ, and SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide8_ymm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide9_xmm_safe(a: &[u64; 9], b: &[u64; 9], out: &mut [u64; 18]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when PCLMULQDQ and
    // SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide9_xmm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clmul_wide9_ymm_safe(a: &[u64; 9], b: &[u64; 9], out: &mut [u64; 18]) {
    // SAFETY: `detect_x86_wide` only returns this pointer when AVX2,
    // VPCLMULQDQ, and SSE4.1 are available.
    unsafe { crate::x86::gf2m_wide::clmul_wide9_ymm(a, b, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn dot2_ymm_safe(a: &[[u64; 2]], b: &[[u64; 2]]) -> [u64; 4] {
    assert_eq!(a.len(), b.len());
    // SAFETY: detect_x86_wide checks AVX2 and VPCLMULQDQ before exposing this function.
    unsafe { crate::x86::gf2m_wide::dot2_ymm(a, b) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn dot2_xmm_safe(a: &[[u64; 2]], b: &[[u64; 2]]) -> [u64; 4] {
    assert_eq!(a.len(), b.len());
    // SAFETY: detect_x86_wide checks PCLMULQDQ and SSE4.1 (including SSE2) before exposing this function.
    unsafe { crate::x86::gf2m_wide::dot2_xmm(a, b) }
}

/// Helpers shared between this module's tests and the x86 kernel tests.
#[cfg(test)]
pub(crate) mod test_helpers {
    /// Scalar schoolbook reference built on `crate::clmul_u64_scalar`.
    pub(crate) fn scalar_ref<const N: usize>(a: &[u64; N], b: &[u64; N]) -> Vec<u64> {
        let mut out = vec![0u64; 2 * N];
        for i in 0..N {
            for j in 0..N {
                let p = crate::clmul_u64_scalar(a[i], b[j]);
                out[i + j] ^= p as u64;
                out[i + j + 1] ^= (p >> 64) as u64;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::scalar_ref;
    use super::*;

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn unreduced_dot_matches_schoolbook() {
        let Some(fns) = detect_wide() else { return };
        let mut lanes = vec![fns.dot128];
        if crate::cpu_features::has_pclmulqdq() && std::arch::is_x86_feature_detected!("sse4.1") {
            lanes.push(dot2_xmm_safe);
        }
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut word = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let values: Vec<_> = (0..130).map(|_| [word(), word()]).collect();
        let (a, b) = values.split_at(65);
        for n in [0, 1, 2, 3, 63, 64, 65] {
            let mut expected = [0; 4];
            for (x, y) in a[..n].iter().zip(b) {
                for (dst, src) in expected.iter_mut().zip(scalar_ref(x, y)) {
                    *dst ^= src;
                }
            }
            for dot in &lanes {
                assert_eq!(dot(&a[..n], &b[..n]), expected);
            }
        }
    }

    #[test]
    fn detect_returns_some_when_pclmulqdq_available() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1") {
                let fns = fns.expect("expected PCLMULQDQ-backed kernel on this host");
                assert!(
                    fns.name == "pclmulqdq-scalar-xmm" || fns.name == "avx2+vpclmulqdq-ymm",
                    "unexpected kernel name: {}",
                    fns.name
                );
                let wide = detect_wide().expect("detect() implies detect_wide()");
                assert_eq!(wide.name, fns.name);
                let f571 = detect_571().expect("expected GF(2^571) kernel on this host");
                assert_eq!(f571.name, fns.name);
            }
        }
    }

    #[test]
    fn dispatched_kernel_matches_scalar() {
        let fns = crate::contract::require_detected("gf2m_wide::detect()", detect());
        let cases: [([u64; 4], [u64; 4]); 4] = [
            ([0, 0, 0, 0], [1, 2, 3, 4]),
            ([1, 1, 1, 1], [1, 1, 1, 1]),
            (
                [
                    0xDEAD_BEEF_CAFE_BABE,
                    0x0123_4567_89AB_CDEF,
                    0xFEDC_BA98_7654_3210,
                    0xAAAA_5555_AAAA_5555,
                ],
                [
                    0x5555_AAAA_5555_AAAA,
                    0x1122_3344_5566_7788,
                    0xFFFF_FFFF_0000_0000,
                    0x0F0F_F0F0_0F0F_F0F0,
                ],
            ),
            (
                [u64::MAX, u64::MAX, u64::MAX, u64::MAX],
                [u64::MAX, u64::MAX, u64::MAX, u64::MAX],
            ),
        ];
        for (a, b) in cases {
            let mut got = [0u64; 8];
            (fns.clmul)(&a, &b, &mut got);
            let expected = scalar_ref(&a, &b);
            assert_eq!(
                got.as_slice(),
                expected.as_slice(),
                "{} mismatch for a={a:?}, b={b:?}",
                fns.name
            );
        }
    }

    #[test]
    fn dispatched_wide571_kernel_matches_scalar() {
        let fns = crate::contract::require_detected("gf2m_wide::detect_571()", detect_571());
        let cases: [([u64; 9], [u64; 9]); 3] = [
            ([0; 9], [1, 2, 3, 4, 5, 6, 7, 8, 9]),
            ([1; 9], [1; 9]),
            (
                [
                    0xDEAD_BEEF_CAFE_BABE,
                    0x0123_4567_89AB_CDEF,
                    0xFEDC_BA98_7654_3210,
                    0xAAAA_5555_AAAA_5555,
                    0x1357_9BDF_2468_ACE0,
                    0x0F0F_F0F0_3333_CCCC,
                    0xFFFF_0000_FFFF_0000,
                    0x1111_2222_3333_4444,
                    0x07FF_FFFF_FFFF_FFFF,
                ],
                [
                    0x5555_AAAA_5555_AAAA,
                    0x1122_3344_5566_7788,
                    0xFFFF_FFFF_0000_0000,
                    0x0F0F_F0F0_0F0F_F0F0,
                    0x2468_ACE0_1357_9BDF,
                    0x3333_CCCC_0F0F_F0F0,
                    0x0000_FFFF_0000_FFFF,
                    0x4444_3333_2222_1111,
                    0x03FF_FFFF_FFFF_FFFF,
                ],
            ),
        ];
        for (a, b) in cases {
            let mut got = [0u64; 18];
            (fns.clmul)(&a, &b, &mut got);
            let expected = scalar_ref(&a, &b);
            assert_eq!(
                got.as_slice(),
                expected.as_slice(),
                "{} mismatch for a={a:?}, b={b:?}",
                fns.name
            );
        }
    }
}

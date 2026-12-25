//! Generic AVX2 batch entry points for the bipedal-like
//! [`crate::bipedal::framework::BatchedBipedalLike`] framework. Each
//! `run_*_batch::<C>` function is generic over a per-prime
//! [`BipedalLikeConfig`] `C` whose two lane types are both `Avx2Lane`;
//! [`run_permanent4`] keeps four F_3 matrices in those lanes for a whole
//! Ryser/Gray walk. Every caller detects AVX2 at runtime before invoking a
//! function here.

use core::arch::x86_64::_mm256_srli_epi64;

use crate::bipedal::framework::{BatchedBipedalLike, BipedalLikeConfig};
use crate::bipedal::lanes::{Avx2Lane, BipedalLogicalLanes};
use crate::bipedal::Bipedal3x4;

/// Apply a bipedal-like add over canonical `(mag, sgn)` u64-word streams via AVX2.
///
/// One AVX2 lane consumes 4 × `u64` (256 logical lanes). All six slices
/// must be the same length and a multiple of 4; an empty input is a no-op.
///
/// # Safety
///
/// AVX2 must be available at runtime (verify via
/// `is_x86_feature_detected!("avx2")`). All six slices share length
/// divisible by 4; behaviour is undefined otherwise.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_add_batch<C>(
    mag1: &[u64],
    sgn1: &[u64],
    mag2: &[u64],
    sgn2: &[u64],
    out_mag: &mut [u64],
    out_sgn: &mut [u64],
) where
    C: BipedalLikeConfig<MagLane = Avx2Lane, SgnLane = Avx2Lane>,
{
    debug_assert_eq!(mag1.len() % 4, 0);
    debug_assert_eq!(mag1.len(), sgn1.len());
    debug_assert_eq!(mag1.len(), mag2.len());
    debug_assert_eq!(mag1.len(), sgn2.len());
    debug_assert_eq!(mag1.len(), out_mag.len());
    debug_assert_eq!(mag1.len(), out_sgn.len());
    let n = mag1.len();
    // SAFETY: AVX2 + bounds + multiple-of-4 are caller's preconditions.
    unsafe {
        let mut i = 0usize;
        while i < n {
            let v_m1 = Avx2Lane::loadu(mag1, i);
            let v_s1 = Avx2Lane::loadu(sgn1, i);
            let v_m2 = Avx2Lane::loadu(mag2, i);
            let v_s2 = Avx2Lane::loadu(sgn2, i);
            let (m, s) = BatchedBipedalLike::<C>::add(v_m1, v_s1, v_m2, v_s2);
            Avx2Lane::storeu(out_mag, i, m);
            Avx2Lane::storeu(out_sgn, i, s);
            i += 4;
        }
    }
}

/// Apply a bipedal-like sub over canonical `(mag, sgn)` u64-word streams via AVX2.
///
/// Computes `(mag1, sgn1) - (mag2, sgn2)`; see [`run_add_batch`] for the
/// slice-shape contract.
///
/// # Safety
///
/// AVX2 must be available at runtime. All six slices share length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_sub_batch<C>(
    mag1: &[u64],
    sgn1: &[u64],
    mag2: &[u64],
    sgn2: &[u64],
    out_mag: &mut [u64],
    out_sgn: &mut [u64],
) where
    C: BipedalLikeConfig<MagLane = Avx2Lane, SgnLane = Avx2Lane>,
{
    debug_assert_eq!(mag1.len() % 4, 0);
    debug_assert_eq!(mag1.len(), sgn1.len());
    debug_assert_eq!(mag1.len(), mag2.len());
    debug_assert_eq!(mag1.len(), sgn2.len());
    debug_assert_eq!(mag1.len(), out_mag.len());
    debug_assert_eq!(mag1.len(), out_sgn.len());
    let n = mag1.len();
    // SAFETY: AVX2 + bounds + multiple-of-4 are caller's preconditions.
    unsafe {
        let mut i = 0usize;
        while i < n {
            let v_m1 = Avx2Lane::loadu(mag1, i);
            let v_s1 = Avx2Lane::loadu(sgn1, i);
            let v_m2 = Avx2Lane::loadu(mag2, i);
            let v_s2 = Avx2Lane::loadu(sgn2, i);
            let (m, s) = BatchedBipedalLike::<C>::sub(v_m1, v_s1, v_m2, v_s2);
            Avx2Lane::storeu(out_mag, i, m);
            Avx2Lane::storeu(out_sgn, i, s);
            i += 4;
        }
    }
}

/// Apply a bipedal-like mul over canonical `(mag, sgn)` u64-word streams via AVX2.
///
/// Computes `(mag1, sgn1) * (mag2, sgn2)`; see [`run_add_batch`] for the
/// slice-shape contract.
///
/// # Safety
///
/// AVX2 must be available at runtime. All six slices share length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_mul_batch<C>(
    mag1: &[u64],
    sgn1: &[u64],
    mag2: &[u64],
    sgn2: &[u64],
    out_mag: &mut [u64],
    out_sgn: &mut [u64],
) where
    C: BipedalLikeConfig<MagLane = Avx2Lane, SgnLane = Avx2Lane>,
{
    debug_assert_eq!(mag1.len() % 4, 0);
    debug_assert_eq!(mag1.len(), sgn1.len());
    debug_assert_eq!(mag1.len(), mag2.len());
    debug_assert_eq!(mag1.len(), sgn2.len());
    debug_assert_eq!(mag1.len(), out_mag.len());
    debug_assert_eq!(mag1.len(), out_sgn.len());
    let n = mag1.len();
    // SAFETY: AVX2 + bounds + multiple-of-4 are caller's preconditions.
    unsafe {
        let mut i = 0usize;
        while i < n {
            let v_m1 = Avx2Lane::loadu(mag1, i);
            let v_s1 = Avx2Lane::loadu(sgn1, i);
            let v_m2 = Avx2Lane::loadu(mag2, i);
            let v_s2 = Avx2Lane::loadu(sgn2, i);
            let (m, s) = BatchedBipedalLike::<C>::mul(v_m1, v_s1, v_m2, v_s2);
            Avx2Lane::storeu(out_mag, i, m);
            Avx2Lane::storeu(out_sgn, i, s);
            i += 4;
        }
    }
}

/// Apply a bipedal-like neg over canonical `(mag, sgn)` u64-word streams via AVX2.
///
/// # Safety
///
/// AVX2 must be available at runtime. All four slices share length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_neg_batch<C>(mag: &[u64], sgn: &[u64], out_mag: &mut [u64], out_sgn: &mut [u64])
where
    C: BipedalLikeConfig<MagLane = Avx2Lane, SgnLane = Avx2Lane>,
{
    debug_assert_eq!(mag.len() % 4, 0);
    debug_assert_eq!(mag.len(), sgn.len());
    debug_assert_eq!(mag.len(), out_mag.len());
    debug_assert_eq!(mag.len(), out_sgn.len());
    let n = mag.len();
    // SAFETY: AVX2 + bounds + multiple-of-4 are caller's preconditions.
    unsafe {
        let mut i = 0usize;
        while i < n {
            let v_m = Avx2Lane::loadu(mag, i);
            let v_s = Avx2Lane::loadu(sgn, i);
            let (m, s) = BatchedBipedalLike::<C>::neg(v_m, v_s);
            Avx2Lane::storeu(out_mag, i, m);
            Avx2Lane::storeu(out_sgn, i, s);
            i += 4;
        }
    }
}

/// # Safety
///
/// The host supports AVX2. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[inline(always)]
unsafe fn fold_step<const SHIFT: i32>(mag: Avx2Lane, sgn: Avx2Lane) -> (Avx2Lane, Avx2Lane) {
    // SAFETY: the enclosing permanent kernel establishes AVX2. The const
    // shifts are all in 1..64, and Bipedal3x4's multiplication has the same
    // target-feature precondition.
    unsafe {
        let shifted_mag = Avx2Lane(_mm256_srli_epi64::<SHIFT>(mag.0));
        let shifted_sgn = Avx2Lane(_mm256_srli_epi64::<SHIFT>(sgn.0));
        Bipedal3x4::mul(mag, sgn, shifted_mag, shifted_sgn)
    }
}

/// Multiplies the rows of each 64-bit lane that `used` selects into bit 0 of
/// that lane and ignores the others. A zero product clears the magnitude and
/// leaves the sign unspecified, as are the other result bits.
///
/// # Safety
///
/// The host supports AVX2. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn fold_rows(mag: Avx2Lane, sgn: Avx2Lane, used: u64) -> (Avx2Lane, Avx2Lane) {
    // SAFETY: the caller establishes AVX2, and both arrays hold four words.
    unsafe {
        let used_lane = Avx2Lane::loadu(&[used; 4], 0);
        let unused_lane = Avx2Lane::loadu(&[!used; 4], 0);
        let mut mag = Avx2Lane::or(mag, unused_lane);
        let mut sgn = Avx2Lane::and(sgn, used_lane);
        (mag, sgn) = fold_step::<32>(mag, sgn);
        (mag, sgn) = fold_step::<16>(mag, sgn);
        (mag, sgn) = fold_step::<8>(mag, sgn);
        (mag, sgn) = fold_step::<4>(mag, sgn);
        (mag, sgn) = fold_step::<2>(mag, sgn);
        fold_step::<1>(mag, sgn)
    }
}

/// Evaluate four packed single-word F_3 permanents in one AVX2 Gray walk.
///
/// `columns_mag[j][lane]` and `columns_sgn[j][lane]` encode column `j` of
/// matrix `lane` as one canonical bipedal word. Each AVX2 64-bit lane is
/// therefore one independent matrix; the bit positions inside that lane are
/// its rows. The two column slices have length `n`, where `n <= 63`.
///
/// The Gray walk, bipedal column-sum updates, six-step product fold, and Ryser
/// accumulation all remain YMM-resident through [`Bipedal3x4`]. The returned
/// array contains canonical residues in `0..3`, in lane order. Callers pad a
/// partial batch with zero column words and ignore its unused output lanes.
///
/// # Safety
///
/// AVX2 must be available at runtime. Callers must establish this with
/// `is_x86_feature_detected!("avx2")` or invoke the safe function pointer
/// returned by [`crate::bipedal::detect`]. Slice length and `n <= 63`
/// are checked before any load, so invalid shapes panic rather than causing an
/// out-of-bounds SIMD access.
///
/// # Panics
///
/// Panics if the magnitude and sign slices differ in length or contain more
/// than 63 columns.
///
/// # Complexity
///
/// `O(n * 2^n)` AVX2 operations for all four matrices together and `O(1)`
/// auxiliary storage beyond the packed columns supplied by the caller.
#[target_feature(enable = "avx2")]
pub unsafe fn run_permanent4(columns_mag: &[[u64; 4]], columns_sgn: &[[u64; 4]]) -> [u64; 4] {
    assert_eq!(
        columns_mag.len(),
        columns_sgn.len(),
        "run_permanent4: magnitude/sign column counts must match"
    );
    let n = columns_mag.len();
    assert!(n <= 63, "run_permanent4: n must be <= 63; got {n}");
    if n == 0 {
        return [1; 4];
    }

    let zeros = [0u64; 4];
    // SAFETY: all arrays loaded below contain exactly four u64 words and this
    // function's target_feature attribute establishes AVX2.
    unsafe {
        let zero = Avx2Lane::loadu(&zeros, 0);
        let mut col_sum_mag = zero;
        let mut col_sum_sgn = zero;
        let mut total_mag = zero;
        let mut total_sgn = zero;
        let mut subset_size = 0usize;
        let upper = 1u64 << n;

        for k in 1..upper {
            let flip = k.trailing_zeros() as usize;
            let gray = k ^ (k >> 1);
            let column_mag = Avx2Lane::loadu(&columns_mag[flip], 0);
            let column_sgn = Avx2Lane::loadu(&columns_sgn[flip], 0);
            if ((gray >> flip) & 1) == 1 {
                subset_size += 1;
                (col_sum_mag, col_sum_sgn) =
                    Bipedal3x4::add(col_sum_mag, col_sum_sgn, column_mag, column_sgn);
            } else {
                subset_size -= 1;
                (col_sum_mag, col_sum_sgn) =
                    Bipedal3x4::sub(col_sum_mag, col_sum_sgn, column_mag, column_sgn);
            }

            let (term_mag, term_sgn) = fold_rows(col_sum_mag, col_sum_sgn, (1u64 << n) - 1);

            if subset_size % 2 == 1 {
                (total_mag, total_sgn) = Bipedal3x4::sub(total_mag, total_sgn, term_mag, term_sgn);
            } else {
                (total_mag, total_sgn) = Bipedal3x4::add(total_mag, total_sgn, term_mag, term_sgn);
            }
        }

        if n % 2 == 1 {
            (total_mag, total_sgn) = Bipedal3x4::neg(total_mag, total_sgn);
        }

        let mut result_mag = [0u64; 4];
        let mut result_sgn = [0u64; 4];
        Avx2Lane::storeu(&mut result_mag, 0, total_mag);
        Avx2Lane::storeu(&mut result_sgn, 0, total_sgn);
        core::array::from_fn(|lane| {
            if result_mag[lane] & 1 == 0 {
                0
            } else {
                1 + (result_sgn[lane] & 1)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Product of rows `0..n` of one word, one row at a time.
    fn scalar_fold(mag: u64, sgn: u64, n: usize) -> u64 {
        (0..n).fold(1, |product, row| {
            product * ((mag >> row & 1) * (1 + (sgn >> row & 1))) % 3
        })
    }

    #[test]
    fn row_fold_matches_the_scalar_product_at_every_length() {
        crate::contract::require(&[("avx2", is_x86_feature_detected!("avx2"))]);
        let mut state = 0x3f0d;
        for n in 1..=63 {
            // Each matrix lane holds a zero at every row in turn, or none.
            for zero in 0..=n {
                for lane in 0..4 {
                    let mut mag = [u64::MAX; 4];
                    // Rows from `n` up hold noise the fold must ignore.
                    let noise = crate::contract::splitmix64(&mut state) << n;
                    mag[lane] ^= noise;
                    if zero < n {
                        mag[lane] ^= 1 << zero;
                    }
                    // A zero row may carry either sign.
                    let sgn = mag.map(|_| crate::contract::splitmix64(&mut state));
                    let (mut out_mag, mut out_sgn) = ([0u64; 4], [0u64; 4]);
                    // SAFETY: AVX2 was detected above, and every array holds
                    // four words.
                    unsafe {
                        let (m, s) = fold_rows(
                            Avx2Lane::loadu(&mag, 0),
                            Avx2Lane::loadu(&sgn, 0),
                            (1 << n) - 1,
                        );
                        Avx2Lane::storeu(&mut out_mag, 0, m);
                        Avx2Lane::storeu(&mut out_sgn, 0, s);
                    }
                    for i in 0..4 {
                        assert_eq!(
                            (out_mag[i] & 1) * (1 + (out_sgn[i] & 1)),
                            scalar_fold(mag[i], sgn[i], n),
                            "length {n}, zero at row {zero} of lane {lane}, result lane {i}"
                        );
                    }
                }
            }
        }
    }
}

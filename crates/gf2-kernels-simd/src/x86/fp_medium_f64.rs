//! AVX2 + FMA3 (`_mm256_fmadd_pd`) f64-cascade GEMM kernel for medium `Fp<P>`
//! with `P ∈ (251, 65536)`. Inputs are canonical residues, one per `f64` lane;
//! a `4 × 12` register-blocked micro-kernel accumulates exact integer dot
//! products and a vectorised f64 Barrett reduction writes canonical `u16`
//! cells. The signed digit GEMM reuses the tile and stores its exact
//! sums directly for Montgomery recombination.
//!
//! # Safety
//!
//! All public functions are `unsafe`: callers must ensure AVX2 and FMA3 are
//! available at runtime; `crate::fp_medium_f64::detect` returns the safe
//! dispatched table.

#![allow(clippy::too_many_arguments)]

use crate::fp_medium_f64::K_CHUNK_CAP_MAX;
#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

/// Inner `m × n` register-tile dimensions. With f64 at 4 lanes per ymm,
/// `M_R = 4` rows × `N_R = 12` columns is 12 acc + 3 b loads + 1 a
/// broadcast = 16/16 register file.
const M_R: usize = 4;
const N_R: usize = 12;

/// Outer-N panel grouping for the cache-blocked loop nest: the number of
/// B panels that fit a 16 MB L3 budget, sharing one A-pack across every
/// panel in the group.
#[inline]
fn n_c_panels_outer(n_panels: usize, k: usize) -> usize {
    const L3_BUDGET_BYTES: usize = 16 * 1024 * 1024;
    let panel_bytes = k.saturating_mul(N_R).saturating_mul(8);
    if panel_bytes == 0 {
        return n_panels.max(1);
    }
    let blocked = L3_BUDGET_BYTES / panel_bytes;
    blocked.max(1).min(n_panels.max(1))
}

/// Whole-gemm AVX2 + FMA3 f64-cascade kernel for medium primes.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] · bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`. Inputs `a` and `bt` carry
/// canonical residues (value `< p`) one per `f64` lane; `bt` is the
/// row-major transpose of the right operand (length `n * k`, so row
/// `j` holds column `j` of B). The accumulators are reduced after every
/// `min(k, k_chunk_cap)` steps of the k axis, so `k_chunk_cap` bounds the
/// B-panel slice one chunk reads at `k_chunk_cap · N_R · 8` bytes.
///
/// # Safety
///
/// Caller must ensure AVX2 and FMA3 are both available at runtime,
/// `p ∈ (251, 65535]` is an odd prime, and every input lane holds a
/// non-negative integer canonical residue in `[0, p)`.
///
/// The shape assertions bound every access, and the slice references carry
/// pointer validity and exclusive access to `c`.
///
/// # Panics
///
/// Panics if any slice length disagrees with `m`, `k`, `n`, or if
/// `k_chunk_cap` is outside `1..=`[`K_CHUNK_CAP_MAX`], the range in which a
/// chunk's sum stays an exact f64 integer.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn fp_medium_f64_gemm(
    a: &[f64],
    bt: &[f64],
    m: usize,
    k: usize,
    n: usize,
    p: u16,
    k_chunk_cap: usize,
    c: &mut [u16],
) {
    assert!(
        (1..=K_CHUNK_CAP_MAX).contains(&k_chunk_cap),
        "fp_medium_f64_gemm: k_chunk_cap"
    );
    assert_eq!(a.len(), m * k, "fp_medium_f64_gemm: a shape");
    assert_eq!(bt.len(), n * k, "fp_medium_f64_gemm: bt shape");
    assert_eq!(c.len(), m * n, "fp_medium_f64_gemm: c shape");

    if m == 0 || k == 0 || n == 0 {
        // The empty sum over `k` is zero.
        c.fill(0);
        return;
    }

    // Pack B-transpose into N-major f64 panels of width N_R.
    // For each n-panel `j_blk = 0, N_R, 2*N_R, ...` we need
    // `b_packed[panel_offset + t*N_R + j_off] = B[t, j_blk + j_off]
    //                                         = bt[(j_blk + j_off)*k + t]`.
    // Slack lanes in a partial trailing panel are filled with 0.0 so
    // the FMA accumulates zero (semantically harmless; we skip the
    // slack lanes at unpack time).
    let n_panels = n.div_ceil(N_R);
    let panel_stride = k * N_R;
    let mut b_packed: Vec<f64> = vec![0.0f64; n_panels * panel_stride];
    for panel_idx in 0..n_panels {
        let j_blk = panel_idx * N_R;
        let j_end = (j_blk + N_R).min(n);
        let n_eff = j_end - j_blk;
        let panel_off = panel_idx * panel_stride;
        for t in 0..k {
            let dst_row_off = panel_off + t * N_R;
            for j_off in 0..n_eff {
                b_packed[dst_row_off + j_off] = bt[(j_blk + j_off) * k + t];
            }
        }
    }

    // A-pack scratch (one M_R-row block):
    // `a_pack_f64[t * M_R + i] = a[(i_blk + i) * k + t]`. The inner
    // kernel then reads each of M_EFF a-rows as a single
    // `_mm256_broadcast_sd` from a contiguous f64 address.
    let mut a_pack_f64: Vec<f64> = vec![0.0f64; M_R * k];

    let n_c_panels = n_c_panels_outer(n_panels, k);

    let k_chunk = k_chunk_cap.min(k);

    let p_f64 = p as f64;
    let p_inv_f64 = 1.0_f64 / p_f64;

    let m_full = m - (m % M_R);
    let mut n_outer = 0usize;
    while n_outer < n_panels {
        let n_outer_end = (n_outer + n_c_panels).min(n_panels);

        let mut i_blk = 0usize;
        while i_blk < m_full {
            pack_a_block::<4>(a, i_blk, k, &mut a_pack_f64);
            for panel_idx in n_outer..n_outer_end {
                let j_blk = panel_idx * N_R;
                let j_end = (j_blk + N_R).min(n);
                let n_eff = j_end - j_blk;
                let panel_off = panel_idx * panel_stride;
                run_one_panel::<4>(
                    &a_pack_f64,
                    &b_packed,
                    i_blk,
                    k,
                    n,
                    panel_off,
                    j_blk,
                    n_eff,
                    k_chunk,
                    p_f64,
                    p_inv_f64,
                    c,
                );
            }
            i_blk += M_R;
        }
        if i_blk < m {
            let m_eff = m - i_blk;
            macro_rules! run_partial {
                ($me:literal) => {{
                    pack_a_block::<$me>(a, i_blk, k, &mut a_pack_f64);
                    for panel_idx in n_outer..n_outer_end {
                        let j_blk = panel_idx * N_R;
                        let j_end = (j_blk + N_R).min(n);
                        let n_eff = j_end - j_blk;
                        let panel_off = panel_idx * panel_stride;
                        run_one_panel::<$me>(
                            &a_pack_f64,
                            &b_packed,
                            i_blk,
                            k,
                            n,
                            panel_off,
                            j_blk,
                            n_eff,
                            k_chunk,
                            p_f64,
                            p_inv_f64,
                            c,
                        );
                    }
                }};
            }
            match m_eff {
                1 => run_partial!(1),
                2 => run_partial!(2),
                3 => run_partial!(3),
                _ => unreachable!(),
            }
        }

        n_outer = n_outer_end;
    }
}

/// Pre-pack a `M_EFF`-row block of A into `[f64; M_R * k]` in interleaved
/// row-major form `dst[t * M_R + i] = a[(i_blk + i) * k + t]`. The
/// dst slack rows (`i ∈ [M_EFF, M_R)`) hold zeros (already initialised
/// by the caller's zero-fill).
///
/// # Safety
///
/// The host supports AVX2. `M_EFF <= M_R`, `a` holds at least `(i_blk + M_EFF)
/// * k` lanes and `dst` at least `M_R * k`. The references carry pointer
/// validity and exclusive access to `dst`.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn pack_a_block<const M_EFF: usize>(a: &[f64], i_blk: usize, k: usize, dst: &mut [f64]) {
    debug_assert!(dst.len() >= M_R * k);
    debug_assert!(M_EFF <= M_R);
    let a_base = a.as_ptr().add(i_blk * k);
    let dst_base = dst.as_mut_ptr();
    for t in 0..k {
        let dst_row = dst_base.add(t * M_R);
        if M_EFF >= 1 {
            *dst_row = *a_base.add(t);
        }
        if M_EFF >= 2 {
            *dst_row.add(1) = *a_base.add(k + t);
        }
        if M_EFF >= 3 {
            *dst_row.add(2) = *a_base.add(2 * k + t);
        }
        if M_EFF >= 4 {
            *dst_row.add(3) = *a_base.add(3 * k + t);
        }
    }
}

/// Compute one `M_EFF × n_eff` output tile against one B-panel.
///
/// Monomorphisation on `M_EFF` deletes the dead FMA branches for
/// `m_eff < 4`, leaving the steady-state `M_EFF = 4` body with exactly
/// 12 FMAs per inner step.
///
/// `a_pack_f64` is the pre-packed A-row block: `M_R × k` f64 in
/// interleaved row-major (`a_pack_f64[t * M_R + i] = a[(i_blk + i) * k + t]`).
/// `b_packed` is the N-major B-panel buffer: `n_panels × k × N_R` f64;
/// `panel_off` and `n_eff` select the active panel slice.
///
/// # Safety
///
/// The host supports AVX2 and FMA. `M_EFF <= M_R`, `a_pack_f64` holds `M_R *
/// k` lanes, `b_packed` holds `k * N_R` lanes from `panel_off`, and `n_eff <=
/// N_R`. `c` is written through bounds-checked indexing; the references carry
/// pointer validity and exclusive access to it.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn run_one_panel<const M_EFF: usize>(
    a_pack_f64: &[f64],
    b_packed: &[f64],
    i_blk: usize,
    k: usize,
    n: usize,
    panel_off: usize,
    j_blk: usize,
    n_eff: usize,
    k_chunk: usize,
    p_f64: f64,
    p_inv_f64: f64,
    c: &mut [u16],
) {
    let mut acc = [[_mm256_setzero_pd(); 3]; M_R];

    // For k ≤ k_chunk the entire k-axis is one chunk (no
    // intermediate reductions). For k > k_chunk we apply a
    // vectorised f64 Barrett reduction between chunks and re-add the
    // canonical-range remainder into a fresh accumulator. This keeps
    // every intermediate lane ≤ k_chunk · (p-1)² ≤ 2^53.
    let mut t_blk = 0usize;
    while t_blk < k {
        let t_end = (t_blk + k_chunk).min(k);

        accumulate::<M_EFF, M_R, 3>(a_pack_f64, &b_packed[panel_off..], t_blk..t_end, &mut acc);

        // More chunks remain: reduce each lane back into `[0, p)` so the
        // next chunk's additions stay within 2^53.
        if t_end < k {
            for row in &mut acc[..M_EFF] {
                for lane in row {
                    *lane = barrett_reduce_pd(*lane, p_f64, p_inv_f64);
                }
            }
        }

        t_blk = t_end;
    }

    let [r0, r1, r2, r3] = acc;
    store_and_reduce_tile::<M_EFF>(
        r0[0], r0[1], r0[2], r1[0], r1[1], r1[2], r2[0], r2[1], r2[2], r3[0], r3[1], r3[2], n_eff,
        p_f64, p_inv_f64, i_blk, j_blk, n, c,
    );
}

/// # Safety
///
/// AVX2 and FMA are available. Each k step has STRIDE packed A entries
/// (ROWS <= STRIDE) and 4 * VECS packed B entries, through steps.end.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn accumulate<const ROWS: usize, const STRIDE: usize, const VECS: usize>(
    a: &[f64],
    b: &[f64],
    steps: std::ops::Range<usize>,
    acc: &mut [[__m256d; VECS]; M_R],
) {
    const PREFETCH_DIST: usize = 4;
    let prefetch_end = steps.end.saturating_sub(PREFETCH_DIST);
    for t in steps {
        let bp = b.as_ptr().add(t * 4 * VECS);
        let ap = a.as_ptr().add(t * STRIDE);
        if VECS == 3 && t < prefetch_end {
            let next = bp.add(PREFETCH_DIST * 4 * VECS).cast::<i8>();
            _mm_prefetch::<_MM_HINT_T0>(next);
            _mm_prefetch::<_MM_HINT_T0>(next.add(64));
        }
        let bv: [__m256d; VECS] = std::array::from_fn(|j| _mm256_loadu_pd(bp.add(j * 4)));
        for (i, row) in acc[..ROWS].iter_mut().enumerate() {
            let av = _mm256_broadcast_sd(&*ap.add(i));
            for (v, b) in row.iter_mut().zip(bv) {
                *v = _mm256_fmadd_pd(b, av, *v);
            }
        }
    }
}

/// # Safety
///
/// AVX2 and FMA are available. A and B contain zero-padded k-major panels
/// of ROWS and 4 * VECS lanes for all m rows and n columns, respectively.
/// ROWS is at most four, group is positive, and out has m * n cells.
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn signed_product<const ROWS: usize, const VECS: usize>(
    a: &[f64],
    b: &[f64],
    [m, k, n]: [usize; 3],
    group: usize,
    out: &mut [f64],
) {
    let cols = 4 * VECS;
    let panels = n.div_ceil(cols);
    for start in (0..panels).step_by(group) {
        for (i, left) in a.chunks_exact(k * ROWS).enumerate() {
            for j in start..start.saturating_add(group).min(panels) {
                let right = &b[j * k * cols..];
                let mut acc = [[_mm256_setzero_pd(); VECS]; M_R];
                accumulate::<ROWS, ROWS, VECS>(left, right, 0..k, &mut acc);
                let live = (n - j * cols).min(cols);
                for (r, row) in acc[..(m - i * ROWS).min(ROWS)].iter().enumerate() {
                    let offset = (i * ROWS + r) * n + j * cols;
                    let dst = &mut out[offset..offset + live];
                    for (chunk, value) in dst.chunks_mut(4).zip(row) {
                        if chunk.len() == 4 {
                            _mm256_storeu_pd(chunk.as_mut_ptr(), *value);
                        } else {
                            let mut tail = [0.; 4];
                            _mm256_storeu_pd(tail.as_mut_ptr(), *value);
                            chunk.copy_from_slice(&tail[..chunk.len()]);
                        }
                    }
                }
            }
        }
    }
}

/// # Safety
///
/// Requires AVX2/FMA, ROWS ≤ 4, a positive group, and complete k-major
/// padded panels of ROWS and 4·VECS lanes. A contains i32 words. Each B
/// slice stores one integer digit channel with |digit| ≤ 2^15 and k·2^46 ≤ i64::MAX.
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn split_product<const ROWS: usize, const VECS: usize, T>(
    a: &[f64],
    b: [&[f64]; 2],
    [m, k, n]: [usize; 3],
    group: usize,
    finish: impl Fn(i128) -> T,
    out: &mut [T],
) {
    use crate::fp_medium_f64::ExactGemm;
    let cols = 4 * VECS;
    let stride = k * cols;
    let panels = n.div_ceil(cols);
    for start in (0..panels).step_by(group) {
        for (i, left) in a.chunks_exact(k * ROWS).enumerate() {
            for j in start..start.saturating_add(group).min(panels) {
                let mut sums = [[[[0i64; 4]; VECS]; ROWS]; 2];
                for (sum, channel) in sums.iter_mut().zip(b) {
                    let right = &channel[j * stride..];
                    for t in (0..k).step_by(ExactGemm::SPLIT_DEPTH) {
                        let mut acc = [[_mm256_setzero_pd(); VECS]; M_R];
                        accumulate::<ROWS, ROWS, VECS>(
                            left,
                            right,
                            t..(t + ExactGemm::SPLIT_DEPTH).min(k),
                            &mut acc,
                        );
                        for (row, dots) in sum.iter_mut().zip(acc) {
                            for (lanes, dot) in row.iter_mut().zip(dots) {
                                let mut values = [0.; 4];
                                _mm256_storeu_pd(values.as_mut_ptr(), dot);
                                for (dst, x) in lanes.iter_mut().zip(values) {
                                    // Each partial is an exact integer of magnitude ≤ 2^53.
                                    *dst += x.to_int_unchecked::<i64>();
                                }
                            }
                        }
                    }
                }
                let [low, high] = &sums;
                for r in 0..(m - i * ROWS).min(ROWS) {
                    let offset = (i * ROWS + r) * n + j * cols;
                    let live = (n - j * cols).min(cols);
                    for ((dst, &lo), &hi) in out[offset..offset + live]
                        .iter_mut()
                        .zip(low[r].as_flattened())
                        .zip(high[r].as_flattened())
                    {
                        *dst = finish(i128::from(lo) + (i128::from(hi) << i16::BITS));
                    }
                }
            }
        }
    }
}

/// Vectorised f64 Barrett reduction on a single 4-lane ymm.
///
/// Computes `r = x - p · round(x · (1/p))` followed by a single
/// conditional add of `p`. The output is in `[0, p)` provided the input
/// lane is a non-negative exact integer ≤ 2^53.
///
/// # Soundness
///
/// `x ≤ 2^53` is exactly representable in f64. `1/p` has 53 bits of
/// precision so `x · p_inv_f64` is accurate to within 0.5 ulp. After
/// rounding to nearest integer (via `_mm256_round_pd`) the quotient
/// `q` satisfies `|q - x/p| ≤ 1`. The remainder `r = x - q · p` is
/// therefore in `(-p, p)`; a single `r += p` if `r < 0` brings it into
/// `[0, p)`. We never need a second iteration because the quotient
/// error is bounded by 1, not 2.
///
/// # Safety
///
/// The host supports AVX2 and FMA. Every argument is a value, so no pointer,
/// length or aliasing condition applies.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn barrett_reduce_pd(x: __m256d, p_f64: f64, p_inv_f64: f64) -> __m256d {
    let p_vec = _mm256_set1_pd(p_f64);
    let p_inv_vec = _mm256_set1_pd(p_inv_f64);
    let zero_vec = _mm256_setzero_pd();
    let q_approx = _mm256_mul_pd(x, p_inv_vec);
    let q = _mm256_round_pd::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(q_approx);
    // r = x - q · p, via one FMA: r = -(q · p) + x.
    let r = _mm256_fnmadd_pd(q, p_vec, x);
    let neg_mask = _mm256_cmp_pd::<{ _CMP_LT_OQ }>(r, zero_vec);
    let r_plus_p = _mm256_add_pd(r, p_vec);
    _mm256_blendv_pd(r, r_plus_p, neg_mask)
}

/// Store the 12 f64 accumulators of the `4 × 12` tile to scratch,
/// apply f64 Barrett reduction, and write the canonical u16 cells into `c`.
///
/// # Safety
///
/// The host supports AVX2 and FMA. The accumulators are values and `c` is
/// written through bounds-checked indexing, so no pointer or length condition
/// applies; its exclusive reference carries pointer validity.
#[inline]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn store_and_reduce_tile<const M_EFF: usize>(
    acc00: __m256d,
    acc01: __m256d,
    acc02: __m256d,
    acc10: __m256d,
    acc11: __m256d,
    acc12: __m256d,
    acc20: __m256d,
    acc21: __m256d,
    acc22: __m256d,
    acc30: __m256d,
    acc31: __m256d,
    acc32: __m256d,
    n_eff: usize,
    p_f64: f64,
    p_inv_f64: f64,
    i_blk: usize,
    j_blk: usize,
    n: usize,
    c: &mut [u16],
) {
    let r00 = barrett_reduce_pd(acc00, p_f64, p_inv_f64);
    let r01 = barrett_reduce_pd(acc01, p_f64, p_inv_f64);
    let r02 = barrett_reduce_pd(acc02, p_f64, p_inv_f64);
    let r10 = if M_EFF >= 2 {
        barrett_reduce_pd(acc10, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r11 = if M_EFF >= 2 {
        barrett_reduce_pd(acc11, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r12 = if M_EFF >= 2 {
        barrett_reduce_pd(acc12, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r20 = if M_EFF >= 3 {
        barrett_reduce_pd(acc20, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r21 = if M_EFF >= 3 {
        barrett_reduce_pd(acc21, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r22 = if M_EFF >= 3 {
        barrett_reduce_pd(acc22, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r30 = if M_EFF >= 4 {
        barrett_reduce_pd(acc30, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r31 = if M_EFF >= 4 {
        barrett_reduce_pd(acc31, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };
    let r32 = if M_EFF >= 4 {
        barrett_reduce_pd(acc32, p_f64, p_inv_f64)
    } else {
        _mm256_setzero_pd()
    };

    // Store the 12 reduced f64 lanes per row to a stack scratch, then
    // convert lane-by-lane to canonical u16 cells. Each lane is a
    // non-negative integer in `[0, p)` with `p ≤ 65535`, so the f64 →
    // u16 cast is exact.
    let mut tile = [0.0f64; M_R * N_R];
    _mm256_storeu_pd(tile.as_mut_ptr(), r00);
    _mm256_storeu_pd(tile.as_mut_ptr().add(4), r01);
    _mm256_storeu_pd(tile.as_mut_ptr().add(8), r02);
    if M_EFF >= 2 {
        _mm256_storeu_pd(tile.as_mut_ptr().add(N_R), r10);
        _mm256_storeu_pd(tile.as_mut_ptr().add(N_R + 4), r11);
        _mm256_storeu_pd(tile.as_mut_ptr().add(N_R + 8), r12);
    }
    if M_EFF >= 3 {
        _mm256_storeu_pd(tile.as_mut_ptr().add(2 * N_R), r20);
        _mm256_storeu_pd(tile.as_mut_ptr().add(2 * N_R + 4), r21);
        _mm256_storeu_pd(tile.as_mut_ptr().add(2 * N_R + 8), r22);
    }
    if M_EFF >= 4 {
        _mm256_storeu_pd(tile.as_mut_ptr().add(3 * N_R), r30);
        _mm256_storeu_pd(tile.as_mut_ptr().add(3 * N_R + 4), r31);
        _mm256_storeu_pd(tile.as_mut_ptr().add(3 * N_R + 8), r32);
    }

    for i_off in 0..M_EFF {
        for j_off in 0..n_eff {
            let v = tile[i_off * N_R + j_off];
            c[(i_blk + i_off) * n + (j_blk + j_off)] = v as u16;
        }
    }
}

/// `f64` lanes per 256-bit vector: the column step of [`exact_matvec`] and
/// [`exact_matvec_transposed`].
const LANES: usize = 4;
/// Rows per register block of [`exact_matvec`].
const MV_ROWS: usize = 4;
/// Signed digit width of a two-plane vector in [`exact_matvec`] and
/// [`exact_matvec_transposed`].
const MV_DIGIT_BITS: u32 = 16;

/// Products a lane accumulates between reductions when `rows` entries have
/// magnitude at most `h = (p - 1) / 2` and the vector has `planes` planes:
/// `(2^53 - p) / (h · v_max)`, `v_max` being `h` for one plane and `2^15`
/// for a digit plane. Panics for one plane with `p ≥ 2^26`.
fn plane_depth(p: u32, planes: usize) -> usize {
    let h = u64::from(p - 1) / 2;
    let v_max = if planes == 1 {
        assert!(p < 1 << 26, "exact_matvec: one plane needs p < 2^26");
        h
    } else {
        1 << (MV_DIGIT_BITS - 1)
    };
    usize::try_from(((1u64 << f64::MANTISSA_DIGITS) - u64::from(p)) / (h * v_max))
        .unwrap_or(usize::MAX)
}

/// `(∑_d 2^{16d} sums[d]) mod p` for the plane sums of one output.
fn recombine(sums: &[i64], p: u32) -> u32 {
    let p = i64::from(p);
    sums.iter().rev().fold(0i64, |residue, sum| {
        ((residue << MV_DIGIT_BITS) + sum.rem_euclid(p)).rem_euclid(p)
    }) as u32
}

/// Exact matrix-vector product `out[i] = (∑_t rows[i*k + t] · x_t) mod p`
/// over centred residues `rows` of magnitude at most `h = (p - 1) / 2`,
/// with `m = out.len()`.
///
/// `x` holds one plane (`planes == 1`, `x_t = x[t]`, `|x_t| ≤ h`,
/// `p < 2^26`) or two signed 16-bit digit planes (`planes == 2`,
/// `x_t = x[t] + 2^16 x[k + t]`, each digit of magnitude at most `2^15`).
/// Lanes reduce after every [`plane_depth`] steps. The scalar tail columns,
/// the lane sums and the digit recombination run in `i64`.
///
/// # Safety
///
/// Caller must ensure AVX2 and FMA3 are both available at runtime,
/// `rows.len() == m * k`, `planes` is 1 or 2 and `x.len() == planes * k`.
/// A value outside its stated magnitude gives an unspecified residue.
///
/// # Panics
///
/// Panics unless `p` is odd and at least 3 and, for `k > 0`, one plane has
/// `p < 2^26`.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn exact_matvec(
    rows: &[i32],
    x: &[f64],
    k: usize,
    planes: usize,
    p: u32,
    out: &mut [u32],
) {
    assert!(p % 2 == 1 && p >= 3, "exact_matvec: modulus");
    debug_assert_eq!(rows.len(), out.len() * k);
    debug_assert_eq!(x.len(), planes * k);
    let m = out.len();
    if k == 0 {
        out.fill(0);
        return;
    }
    let depth = plane_depth(p, planes);
    let mut r = 0;
    // Eight accumulators per four-row block: two column vectors of one
    // plane, or one column vector of each of two planes.
    if planes == 1 {
        while r + MV_ROWS <= m {
            matvec_block::<MV_ROWS, 2, 1>(rows, x, k, r, depth, p, out);
            r += MV_ROWS;
        }
        while r < m {
            matvec_block::<1, 2, 1>(rows, x, k, r, depth, p, out);
            r += 1;
        }
    } else {
        while r + MV_ROWS <= m {
            matvec_block::<MV_ROWS, 1, 2>(rows, x, k, r, depth, p, out);
            r += MV_ROWS;
        }
        while r < m {
            matvec_block::<1, 1, 2>(rows, x, k, r, depth, p, out);
            r += 1;
        }
    }
}

/// Rows `r0..r0 + R` of [`exact_matvec`], `V` column vectors per step and
/// `D` planes of `x`.
///
/// # Safety
///
/// AVX2 and FMA are available, `depth >= 1`, `rows` holds `out.len() * k`
/// entries, `x` holds `D * k`, and `r0 + R <= out.len()`.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn matvec_block<const R: usize, const V: usize, const D: usize>(
    rows: &[i32],
    x: &[f64],
    k: usize,
    r0: usize,
    depth: usize,
    p: u32,
    out: &mut [u32],
) {
    let step = LANES * V;
    let steps = k / step;
    let p_f64 = f64::from(p);
    let p_inv_f64 = 1.0 / p_f64;
    let base = rows.as_ptr().add(r0 * k);
    let xp = x.as_ptr();
    let mut acc = [[[_mm256_setzero_pd(); V]; D]; R];
    let mut s = 0;
    while s < steps {
        let end = s + depth.min(steps - s);
        for t in s..end {
            let col = t * step;
            let xv: [[__m256d; V]; D] = std::array::from_fn(|d| {
                std::array::from_fn(|v| _mm256_loadu_pd(xp.add(d * k + col + LANES * v)))
            });
            for (i, row) in acc.iter_mut().enumerate() {
                let rp = base.add(i * k + col);
                for v in 0..V {
                    let a = _mm256_cvtepi32_pd(_mm_loadu_si128(rp.add(LANES * v).cast()));
                    for (plane, xd) in row.iter_mut().zip(&xv) {
                        plane[v] = _mm256_fmadd_pd(a, xd[v], plane[v]);
                    }
                }
            }
        }
        if end < steps {
            for lane in acc.iter_mut().flatten().flatten() {
                *lane = barrett_reduce_pd(*lane, p_f64, p_inv_f64);
            }
        }
        s = end;
    }
    finish_rows(&acc, rows, x, k, steps * step, r0, p, out);
}

/// Writes `out[r0 + i]` from the vector accumulators of row `i` and the
/// scalar columns `tail..k`.
///
/// # Safety
///
/// AVX2 is available, `rows` holds rows `r0..r0 + R` of `k` entries and `x`
/// holds `D * k`.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn finish_rows<const R: usize, const V: usize, const D: usize>(
    acc: &[[[__m256d; V]; D]; R],
    rows: &[i32],
    x: &[f64],
    k: usize,
    tail: usize,
    r0: usize,
    p: u32,
    out: &mut [u32],
) {
    for (i, row_acc) in acc.iter().enumerate() {
        let row = &rows[(r0 + i) * k..(r0 + i + 1) * k];
        let sums: [i64; D] = std::array::from_fn(|d| {
            let mut lanes = [[0.0f64; LANES]; V];
            for (dst, v) in lanes.iter_mut().zip(&row_acc[d]) {
                _mm256_storeu_pd(dst.as_mut_ptr(), *v);
            }
            // Every lane is an integer of magnitude at most 2^53.
            let lane_sum: i64 = lanes.iter().flatten().map(|&lane| lane as i64).sum();
            let xd = &x[d * k..(d + 1) * k];
            lane_sum
                + (tail..k)
                    .map(|t| i64::from(row[t]) * xd[t] as i64)
                    .sum::<i64>()
        });
        out[r0 + i] = recombine(&sums, p);
    }
}

/// [`exact_matvec`] together with `out_t[t] = (∑_i w_i · rows[i*k + t]) mod p`
/// from the same read of `rows`, with `m = out.len()` and `k = out_t.len()`.
///
/// `w` has one or two planes of length `m` under the rule of `x`. The `Aᵀ`
/// sums live in an `f64` row with the planes interleaved per vector (see
/// [`t_slot`]), so the two planes of a column vector never sit 4 KiB apart;
/// each lane gains at most `h · w_max` per row, so the row reduces after
/// every [`plane_depth`]`(p, w_planes)` rows.
///
/// # Safety
///
/// Caller must ensure AVX2 and FMA3 are both available at runtime,
/// `rows.len() == m * k`, `x.len() == x_planes * k` and
/// `w.len() == w_planes * m` with both plane counts 1 or 2. A value outside
/// its stated magnitude gives an unspecified residue.
///
/// # Panics
///
/// Panics unless `p` is odd and at least 3 and, for `m, k > 0`, one plane
/// has `p < 2^26`.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn exact_matvec_transposed(
    rows: &[i32],
    x: &[f64],
    x_planes: usize,
    w: &[f64],
    w_planes: usize,
    p: u32,
    out: &mut [u32],
    out_t: &mut [u32],
) {
    assert!(p % 2 == 1 && p >= 3, "exact_matvec: modulus");
    let (m, k) = (out.len(), out_t.len());
    debug_assert_eq!(rows.len(), m * k);
    debug_assert_eq!(x.len(), x_planes * k);
    debug_assert_eq!(w.len(), w_planes * m);
    if m == 0 || k == 0 {
        out.fill(0);
        out_t.fill(0);
        return;
    }
    let depth_x = plane_depth(p, x_planes);
    let depth_w = plane_depth(p, w_planes);
    let p_f64 = f64::from(p);
    let p_inv_f64 = 1.0 / p_f64;
    let mut acc_t = vec![0.0f64; k.next_multiple_of(LANES) * w_planes];
    let mut since = 0;
    let mut r = 0;
    macro_rules! sweep {
        ($dx:literal, $dw:literal) => {{
            while r < m {
                let block = if r + MV_ROWS <= m { MV_ROWS } else { 1 };
                if since + block > depth_w {
                    reduce_row_pd(&mut acc_t, p_f64, p_inv_f64);
                    since = 0;
                }
                if block == MV_ROWS {
                    sweep_block::<MV_ROWS, $dx, $dw>(rows, x, w, k, r, depth_x, p, out, &mut acc_t);
                } else {
                    sweep_block::<1, $dx, $dw>(rows, x, w, k, r, depth_x, p, out, &mut acc_t);
                }
                since += block;
                r += block;
            }
        }};
    }
    // With two planes the broadcasts of `w` spill to memory operands, which
    // the load ports absorb.
    match (x_planes, w_planes) {
        (1, 1) => sweep!(1, 1),
        (1, _) => sweep!(1, 2),
        (_, 1) => sweep!(2, 1),
        _ => sweep!(2, 2),
    }
    for (t, slot) in out_t.iter_mut().enumerate() {
        // Every lane is an integer of magnitude at most 2^53.
        let mut sums = [0i64; 2];
        for (d, sum) in sums[..w_planes].iter_mut().enumerate() {
            *sum = acc_t[t_slot(w_planes, d, t)] as i64;
        }
        *slot = recombine(&sums[..w_planes], p);
    }
}

/// Rows `r0..r0 + R` of [`exact_matvec_transposed`], `DX` planes of `x` and
/// `DW` planes of `w`.
///
/// # Safety
///
/// AVX2 and FMA are available, `depth_x >= 1`, and with `m = out.len()` and
/// `acc_t` of `DW` planes of `k` rounded up to whole vectors: `rows` holds `m * k` entries, `x` holds `DX * k`,
/// `w` holds `DW * m`, and `r0 + R <= m`.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn sweep_block<const R: usize, const DX: usize, const DW: usize>(
    rows: &[i32],
    x: &[f64],
    w: &[f64],
    k: usize,
    r0: usize,
    depth_x: usize,
    p: u32,
    out: &mut [u32],
    acc_t: &mut [f64],
) {
    let m = out.len();
    let steps = k / LANES;
    let p_f64 = f64::from(p);
    let p_inv_f64 = 1.0 / p_f64;
    let base = rows.as_ptr().add(r0 * k);
    let xp = x.as_ptr();
    let tp = acc_t.as_mut_ptr();
    let wv: [[__m256d; DW]; R] =
        std::array::from_fn(|i| std::array::from_fn(|d| _mm256_set1_pd(w[d * m + r0 + i])));
    let mut acc = [[[_mm256_setzero_pd(); 1]; DX]; R];
    let mut s = 0;
    while s < steps {
        let end = s + depth_x.min(steps - s);
        for t in s..end {
            let col = t * LANES;
            let xv: [__m256d; DX] = std::array::from_fn(|d| _mm256_loadu_pd(xp.add(d * k + col)));
            let a: [__m256d; R] = std::array::from_fn(|i| {
                _mm256_cvtepi32_pd(_mm_loadu_si128(base.add(i * k + col).cast()))
            });
            for (row, &ai) in acc.iter_mut().zip(&a) {
                for (plane, &xd) in row.iter_mut().zip(&xv) {
                    plane[0] = _mm256_fmadd_pd(ai, xd, plane[0]);
                }
            }
            for d in 0..DW {
                let slot = tp.add(t_slot(DW, d, col));
                let mut tv = _mm256_loadu_pd(slot);
                for (ai, wi) in a.iter().zip(&wv) {
                    tv = _mm256_fmadd_pd(*ai, wi[d], tv);
                }
                _mm256_storeu_pd(slot, tv);
            }
        }
        if end < steps {
            for lane in acc.iter_mut().flatten().flatten() {
                *lane = barrett_reduce_pd(*lane, p_f64, p_inv_f64);
            }
        }
        s = end;
    }
    let tail = steps * LANES;
    for i in 0..R {
        let row = &rows[(r0 + i) * k..(r0 + i + 1) * k];
        for d in 0..DW {
            let wi = w[d * m + r0 + i];
            for t in tail..k {
                acc_t[t_slot(DW, d, t)] += wi * f64::from(row[t]);
            }
        }
    }
    finish_rows(&acc, rows, x, k, tail, r0, p, out);
}

/// Index of plane `d`, column `t` in an `Aᵀ` row of `planes` planes: each
/// vector of `LANES` columns holds its planes side by side.
#[inline]
fn t_slot(planes: usize, d: usize, t: usize) -> usize {
    (t / LANES * planes + d) * LANES + t % LANES
}

/// Reduces every entry of `row` to `[0, p)`: [`barrett_reduce_pd`] on whole
/// vectors, `i64` on the tail.
///
/// # Safety
///
/// AVX2 and FMA are available and every entry is an integer of magnitude at
/// most `2^53`.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn reduce_row_pd(row: &mut [f64], p_f64: f64, p_inv_f64: f64) {
    let (chunks, rest) = row.as_chunks_mut::<LANES>();
    for chunk in chunks {
        let v = barrett_reduce_pd(_mm256_loadu_pd(chunk.as_ptr()), p_f64, p_inv_f64);
        _mm256_storeu_pd(chunk.as_mut_ptr(), v);
    }
    for lane in rest {
        *lane = (*lane as i64).rem_euclid(p_f64 as i64) as f64;
    }
}

/// Adds a packed product to resident rows.
///
/// # Safety
/// The host supports AVX2 and FMA. Both packed slices have the same depth
/// and the destination has at most four rows.
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn panel_add(a: &[[f64; 4]], b: &[[f64; 12]], c: &mut [[f64; 12]]) {
    // A full tile has constant row indices, so its accumulators stay in
    // registers between the loads and stores of C. A ragged tile indexes
    // them by its live row count, which keeps them in a stack copy.
    if let Ok(c) = <&mut [[f64; 12]; 4]>::try_from(&mut *c) {
        let mut acc: [[__m256d; 3]; 4] = std::array::from_fn(|i| {
            std::array::from_fn(|j| _mm256_loadu_pd(c[i][4 * j..].as_ptr()))
        });
        accumulate::<4, 4, 3>(a.as_flattened(), b.as_flattened(), 0..a.len(), &mut acc);
        for (row, dst) in acc.iter().zip(c) {
            for (v, chunk) in row.iter().zip(dst.as_chunks_mut::<4>().0) {
                _mm256_storeu_pd(chunk.as_mut_ptr(), *v);
            }
        }
        return;
    }
    let mut acc = [[_mm256_setzero_pd(); 3]; 4];
    for (row, dst) in acc.iter_mut().zip(c.iter()) {
        for (v, chunk) in row.iter_mut().zip(dst.as_chunks::<4>().0) {
            *v = _mm256_loadu_pd(chunk.as_ptr());
        }
    }
    accumulate::<4, 4, 3>(a.as_flattened(), b.as_flattened(), 0..a.len(), &mut acc);
    for (row, dst) in acc.iter().zip(c) {
        for (v, chunk) in row.iter().zip(dst.as_chunks_mut::<4>().0) {
            _mm256_storeu_pd(chunk.as_mut_ptr(), *v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fp_medium_f64::K_CHUNK_CAP;

    fn run_for_primes(test: impl Fn(u16)) {
        crate::contract::require(&[(
            "avx2+fma",
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        )]);
        // Sample primes spanning the medium range (251 < p ≤ 65535).
        for &p in &[257u16, 521, 1031, 4099, 16381, 32771, 65521] {
            test(p);
        }
    }

    fn scalar_gemm(a: &[u16], bt: &[u16], m: usize, k: usize, n: usize, p: u16) -> Vec<u16> {
        let mut out = vec![0u16; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc: u64 = 0;
                for t in 0..k {
                    acc += a[i * k + t] as u64 * bt[j * k + t] as u64;
                }
                out[i * n + j] = (acc % p as u64) as u16;
            }
        }
        out
    }

    fn u16_to_f64(xs: &[u16]) -> Vec<f64> {
        xs.iter().map(|&x| x as f64).collect()
    }

    #[test]
    fn gemm_matches_scalar_small_shapes() {
        run_for_primes(|p| {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 1, 8),
                (1, 1, 12),
                (1, 1, 13),
                (4, 1, 12),
                (5, 1, 12),
                (1, 2, 12),
                (4, 64, 12),
                (8, 64, 24),
                (5, 65, 13),
                (4, 67, 17),
            ] {
                let a: Vec<u16> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u16)
                    .collect();
                let bt: Vec<u16> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u16)
                    .collect();
                let a_f = u16_to_f64(&a);
                let bt_f = u16_to_f64(&bt);
                let mut got = vec![0u16; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_medium_f64_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} m={m} k={k} n={n}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_k_chunk_boundary() {
        // k around the `K_CHUNK_CAP` boundary to exercise the
        // multi-chunk Barrett path.
        run_for_primes(|p| {
            for &k in &[
                63usize, 64, 65, 127, 128, 129, 512, 1023, 1024, 1025, 4095, 4096, 4097, 8191, 8192,
            ] {
                let m = 4;
                let n = 12;
                let a: Vec<u16> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u16)
                    .collect();
                let bt: Vec<u16> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u16)
                    .collect();
                let a_f = u16_to_f64(&a);
                let bt_f = u16_to_f64(&bt);
                let mut got = vec![0u16; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_medium_f64_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} k={k}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_at_every_chunk_cap() {
        run_for_primes(|p| {
            let (m, k, n) = (5, 67, 13);
            let a: Vec<u16> = (0..(m * k) as u32)
                .map(|i| ((i * 17 + 1) % p as u32) as u16)
                .collect();
            let bt: Vec<u16> = (0..(n * k) as u32)
                .map(|i| ((i * 23 + 5) % p as u32) as u16)
                .collect();
            let want = scalar_gemm(&a, &bt, m, k, n, p);
            for cap in [1, 2, 66, 67, 68, K_CHUNK_CAP_MAX] {
                let mut got = vec![0u16; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_medium_f64_gemm(&u16_to_f64(&a), &u16_to_f64(&bt), m, k, n, p, cap, &mut got)
                };
                assert_eq!(got, want, "p={p} cap={cap}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_n_panel_boundary() {
        // n that is not a multiple of N_R = 12 → trailing partial panel.
        run_for_primes(|p| {
            for &n in &[1usize, 8, 11, 12, 13, 23, 24, 25, 35, 36, 37] {
                let m = 4;
                let k = 32;
                let a: Vec<u16> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u16)
                    .collect();
                let bt: Vec<u16> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u16)
                    .collect();
                let a_f = u16_to_f64(&a);
                let bt_f = u16_to_f64(&bt);
                let mut got = vec![0u16; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_medium_f64_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} n={n}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_m_partial() {
        // m that is not a multiple of M_R = 4 → trailing partial row tile.
        run_for_primes(|p| {
            for &m in &[1usize, 2, 3, 5, 6, 7, 9] {
                let k = 32;
                let n = 12;
                let a: Vec<u16> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u16)
                    .collect();
                let bt: Vec<u16> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u16)
                    .collect();
                let a_f = u16_to_f64(&a);
                let bt_f = u16_to_f64(&bt);
                let mut got = vec![0u16; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_medium_f64_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} m={m}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_zero_dims() {
        let avail = std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        crate::contract::require(&[("avx2+fma", avail)]);
        let mut out: Vec<u16> = vec![];
        // SAFETY: AVX2 and FMA were detected above.
        unsafe { fp_medium_f64_gemm(&[], &[], 0, 0, 0, 65521, K_CHUNK_CAP, &mut out) };
        assert!(out.is_empty());
    }

    #[test]
    fn gemm_matches_scalar_boundary_lengths() {
        let avail = std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        crate::contract::require(&[("avx2+fma", avail)]);
        let primes = [257u16, 65521];
        let lens = [0usize, 1, 15, 16, 17, 63, 64, 65];
        for &p in &primes {
            for &m in &lens {
                for &k in &lens {
                    for &n in &lens {
                        if m == 0 || k == 0 || n == 0 {
                            // `tests/entry_conditions.rs` covers the
                            // zero-dimension shapes.
                            continue;
                        }
                        let a: Vec<u16> = (0..(m * k) as u32)
                            .map(|i| ((i * 17 + 1) % p as u32) as u16)
                            .collect();
                        let bt: Vec<u16> = (0..(n * k) as u32)
                            .map(|i| ((i * 23 + 5) % p as u32) as u16)
                            .collect();
                        let a_f = u16_to_f64(&a);
                        let bt_f = u16_to_f64(&bt);
                        let mut got = vec![0u16; m * n];
                        // SAFETY: AVX2 and FMA were detected above.
                        unsafe {
                            fp_medium_f64_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got)
                        };
                        let want = scalar_gemm(&a, &bt, m, k, n, p);
                        assert_eq!(got, want, "p={p} m={m} k={k} n={n}");
                    }
                }
            }
        }
    }

    #[test]
    fn barrett_reduce_pd_matches_scalar_mod() {
        let avail = std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        crate::contract::require(&[("avx2+fma", avail)]);
        let primes = [257u64, 521, 1031, 4099, 16381, 32771, 65521];
        for &p in &primes {
            let p_f = p as f64;
            let p_inv = 1.0_f64 / p_f;
            let samples: Vec<u64> = (0u64..32)
                .chain((0..16).map(|i| (i + 1) * p - 1))
                .chain([
                    0,
                    p - 1,
                    p,
                    p + 1,
                    p * p,
                    p * p + 7,
                    (1u64 << 32) - 1,
                    (1u64 << 44),
                    (1u64 << 50),
                    (1u64 << 53) - 1, // largest exact integer in f64
                ])
                .collect();
            for chunk in samples.chunks(4) {
                let mut buf = [0.0f64; 4];
                for (i, &v) in chunk.iter().enumerate() {
                    buf[i] = v as f64;
                }
                // SAFETY: AVX2 and FMA were detected above. `buf` holds the
                // four lanes the load reads.
                let v = unsafe { _mm256_loadu_pd(buf.as_ptr()) };
                // SAFETY: AVX2 and FMA were detected above.
                let r = unsafe { barrett_reduce_pd(v, p_f, p_inv) };
                let mut out = [0.0f64; 4];
                // SAFETY: AVX2 and FMA were detected above. `out` holds the
                // four lanes the store writes.
                unsafe { _mm256_storeu_pd(out.as_mut_ptr(), r) };
                for (i, &v) in chunk.iter().enumerate() {
                    let expected = (v % p) as f64;
                    assert_eq!(
                        out[i], expected,
                        "barrett_reduce_pd: p={p} v={v} got={} expected={}",
                        out[i], expected
                    );
                }
            }
        }
    }
}

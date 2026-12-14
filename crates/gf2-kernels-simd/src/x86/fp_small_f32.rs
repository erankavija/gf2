//! AVX2 + FMA3 f32-cascade GEMM micro-kernel for small `Fp<P>` with `P <= 251`.
//! Inputs are canonical residues, one per `f32` lane; a `4 × 24`
//! register-blocked micro-kernel accumulates exact integer sums in chunks of at
//! most `floor(2^24 / (p-1)²)` k steps and writes canonical bytes.
//! The Schur tile adds the exact products of k-major panels to destination
//! residues and reduces them. For u16 primes it widens the packed f32
//! operands to f64 before multiplying.
//!
//! # Safety
//!
//! All public functions are `unsafe`: callers must ensure AVX2 and FMA3 are
//! available at runtime; `crate::fp_small_f32::detect` returns the safe
//! dispatched table.

#![allow(clippy::too_many_arguments)]

use core::arch::x86_64::*;

use crate::fp_small_f32::{max_schur_depth, M_R, N_R};

/// Outer-N panel grouping for the cache-blocked loop nest: the number of
/// B panels that fit a 16 MB L3 budget, sharing one A-pack across every
/// panel in the group.
#[inline]
fn n_c_panels_outer(n_panels: usize, k: usize) -> usize {
    const L3_BUDGET_BYTES: usize = 16 * 1024 * 1024;
    let panel_bytes = k.saturating_mul(N_R).saturating_mul(4);
    if panel_bytes == 0 {
        return n_panels.max(1);
    }
    let blocked = L3_BUDGET_BYTES / panel_bytes;
    blocked.max(1).min(n_panels.max(1))
}

/// Whole-gemm AVX2 + FMA3 f32-cascade kernel for small primes.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] · bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`. Inputs `a` and `bt` carry
/// canonical residues (value `< p`) one per `f32` lane; `bt` is the
/// row-major transpose of the right operand (length `n * k`, so row
/// `j` holds column `j` of B). Each f32 chunk has at most
/// `min(floor(2^24 / (p-1)²), k_chunk_cap)` terms. The resulting integer
/// sums are reduced before a chunk could exceed the signed lane range.
///
/// # Safety
///
/// Caller must ensure AVX2 and FMA3 are both available at runtime,
/// `p ∈ [3, 251]` is an odd prime, and every input lane holds a
/// non-negative integer canonical residue in `[0, p)`.
///
/// The shape assertions bound every access, and the slice references carry
/// pointer validity and exclusive access to `c`.
///
/// # Panics
///
/// Panics if any slice length disagrees with `m`, `k`, `n`, or if
/// `k_chunk_cap` is zero.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn fp_small_f32_gemm(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk_cap: usize,
    c: &mut [u8],
) {
    assert!(k_chunk_cap > 0, "fp_small_f32_gemm: k_chunk_cap");
    let k_chunk = max_schur_depth(u16::from(p)).min(k_chunk_cap);
    let reduce_every = integer_reduction_interval(p, k_chunk, i32::MAX as u32);
    fp_small_f32_gemm_chunked(a, bt, m, k, n, p, k_chunk, reduce_every, c);
}

/// # Safety
///
/// As [`fp_small_f32_gemm`]. The positive `k_chunk` is at most
/// the byte-prime [`max_schur_depth`]. The positive `reduce_every` is a multiple of `k_chunk`
/// and no greater than the integer-stage bound for this kernel.
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn fp_small_f32_gemm_chunked(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk: usize,
    reduce_every: usize,
    c: &mut [u8],
) {
    assert_eq!(a.len(), m * k, "fp_small_f32_gemm: a shape");
    assert_eq!(bt.len(), n * k, "fp_small_f32_gemm: bt shape");
    assert_eq!(c.len(), m * n, "fp_small_f32_gemm: c shape");

    if m == 0 || k == 0 || n == 0 {
        // The empty sum over `k` is zero.
        c.fill(0);
        return;
    }

    // Pack B-transpose (n × k row-major: row j == column j of B) into
    // N-major f32 panels of width N_R, each `k × N_R` row-major:
    // `b_packed[panel_offset + t*N_R + j_off] = bt[(j_blk + j_off)*k + t]`.
    // Unused lanes of a partial trailing panel stay 0.0 and are not read
    // at unpack time.
    let n_panels = n.div_ceil(N_R);
    let panel_stride = k * N_R;
    let mut b_packed: Vec<f32> = vec![0.0f32; n_panels * panel_stride];
    // Outer loop over t so the inner write is the contiguous N_R-wide
    // row of the panel.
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

    let p_i32 = p as i32;

    // A-pack (per row-tile): `a_pack_f32[t*M_R + i] = a[(i_blk + i) * k + t]`,
    // so the inner kernel reads the M_EFF a-rows as `_mm256_broadcast_ss`
    // from contiguous f32 addresses.
    let mut a_pack_f32: Vec<f32> = vec![0.0; M_R * k];

    let n_c_panels = n_c_panels_outer(n_panels, k);

    // Loop nesting:
    //
    //   for n_outer (group of n_c_panels panels):
    //     for i_blk:
    //       pack_a(i_blk)
    //       for panel in n_outer:
    //         run_one_panel(panel, i_blk)
    //
    // `run_one_panel` is monomorphised on `M_EFF`: `M_EFF = M_R = 4` for
    // the steady state and `M_EFF < 4` for the trailing rows.
    let m_full = m - (m % M_R);
    let mut n_outer = 0usize;
    while n_outer < n_panels {
        let n_outer_end = (n_outer + n_c_panels).min(n_panels);

        let mut i_blk = 0usize;
        while i_blk < m_full {
            pack_a_block::<4>(a, i_blk, k, &mut a_pack_f32);
            for panel_idx in n_outer..n_outer_end {
                let j_blk = panel_idx * N_R;
                let j_end = (j_blk + N_R).min(n);
                let n_eff = j_end - j_blk;
                let panel_off = panel_idx * panel_stride;
                run_one_panel::<4>(
                    &a_pack_f32,
                    &b_packed,
                    i_blk,
                    k,
                    n,
                    panel_off,
                    j_blk,
                    n_eff,
                    k_chunk,
                    reduce_every,
                    p_i32,
                    c,
                );
            }
            i_blk += M_R;
        }
        if i_blk < m {
            let m_eff = m - i_blk;
            macro_rules! run_partial {
                ($me:literal) => {{
                    pack_a_block::<$me>(a, i_blk, k, &mut a_pack_f32);
                    for panel_idx in n_outer..n_outer_end {
                        let j_blk = panel_idx * N_R;
                        let j_end = (j_blk + N_R).min(n);
                        let n_eff = j_end - j_blk;
                        let panel_off = panel_idx * panel_stride;
                        run_one_panel::<$me>(
                            &a_pack_f32,
                            &b_packed,
                            i_blk,
                            k,
                            n,
                            panel_off,
                            j_blk,
                            n_eff,
                            k_chunk,
                            reduce_every,
                            p_i32,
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

/// Whole-gemm entry point with a vectorized output reduction. Same f32
/// inputs and u8 outputs as [`fp_small_f32_gemm`], but applies an AVX2
/// Barrett reduction at the end of each tile instead of the per-cell
/// scalar `% p`.
///
/// # Safety
///
/// Caller must ensure AVX2 and FMA3 are both available at runtime,
/// `p ∈ [3, 251]` is an odd prime, and every input lane holds a
/// non-negative integer canonical residue in `[0, p)`.
///
/// The shape assertions bound every access, and the slice references carry
/// pointer validity and exclusive access to `c`.
///
/// # Panics
///
/// Panics if any slice length disagrees with `m`, `k`, `n`, or if
/// `k_chunk_cap` is zero.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn fp_small_f32_gemm_route_a(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk_cap: usize,
    c: &mut [u8],
) {
    assert!(k_chunk_cap > 0, "fp_small_f32_gemm_route_a: k_chunk_cap");
    let k_chunk = max_schur_depth(u16::from(p)).min(k_chunk_cap);
    let reduce_every = integer_reduction_interval(p, k_chunk, u32::MAX);
    fp_small_f32_gemm_route_a_chunked(a, bt, m, k, n, p, k_chunk, reduce_every, c);
}

/// # Safety
///
/// As [`fp_small_f32_gemm_route_a`]. The positive `k_chunk` is at most
/// the byte-prime [`max_schur_depth`]. The positive `reduce_every` is a multiple of `k_chunk`
/// and no greater than the integer-stage bound for this kernel.
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn fp_small_f32_gemm_route_a_chunked(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk: usize,
    reduce_every: usize,
    c: &mut [u8],
) {
    assert_eq!(a.len(), m * k, "fp_small_f32_gemm_route_a: a shape");
    assert_eq!(bt.len(), n * k, "fp_small_f32_gemm_route_a: bt shape");
    assert_eq!(c.len(), m * n, "fp_small_f32_gemm_route_a: c shape");

    if m == 0 || k == 0 || n == 0 {
        // The empty sum over `k` is zero.
        c.fill(0);
        return;
    }

    let n_panels = n.div_ceil(N_R);
    let panel_stride = k * N_R;
    let mut b_packed: Vec<f32> = vec![0.0f32; n_panels * panel_stride];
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

    let p_i32 = p as i32;
    let mut a_pack_f32: Vec<f32> = vec![0.0; M_R * k];

    let n_c_panels = n_c_panels_outer(n_panels, k);

    let m_full = m - (m % M_R);
    let mut n_outer = 0usize;
    while n_outer < n_panels {
        let n_outer_end = (n_outer + n_c_panels).min(n_panels);
        let mut i_blk = 0usize;
        while i_blk < m_full {
            pack_a_block::<4>(a, i_blk, k, &mut a_pack_f32);
            for panel_idx in n_outer..n_outer_end {
                let j_blk = panel_idx * N_R;
                let j_end = (j_blk + N_R).min(n);
                let n_eff = j_end - j_blk;
                let panel_off = panel_idx * panel_stride;
                run_one_panel_route_a::<4>(
                    &a_pack_f32,
                    &b_packed,
                    i_blk,
                    k,
                    n,
                    panel_off,
                    j_blk,
                    n_eff,
                    k_chunk,
                    reduce_every,
                    p_i32,
                    c,
                );
            }
            i_blk += M_R;
        }
        if i_blk < m {
            let m_eff = m - i_blk;
            macro_rules! run_partial_route_a {
                ($me:literal) => {{
                    pack_a_block::<$me>(a, i_blk, k, &mut a_pack_f32);
                    for panel_idx in n_outer..n_outer_end {
                        let j_blk = panel_idx * N_R;
                        let j_end = (j_blk + N_R).min(n);
                        let n_eff = j_end - j_blk;
                        let panel_off = panel_idx * panel_stride;
                        run_one_panel_route_a::<$me>(
                            &a_pack_f32,
                            &b_packed,
                            i_blk,
                            k,
                            n,
                            panel_off,
                            j_blk,
                            n_eff,
                            k_chunk,
                            reduce_every,
                            p_i32,
                            c,
                        );
                    }
                }};
            }
            match m_eff {
                1 => run_partial_route_a!(1),
                2 => run_partial_route_a!(2),
                3 => run_partial_route_a!(3),
                _ => unreachable!(),
            }
        }
        n_outer = n_outer_end;
    }
}

/// # Safety
///
/// AVX2 and FMA are available, `M_EFF <= M_R`, and the two panels cover
/// every row of `steps` at strides `M_R` and `N_R` respectively.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn accumulate_chunk<const M_EFF: usize>(
    a_pack_base: *const f32,
    b_panel_base: *const f32,
    steps: std::ops::Range<usize>,
    mut acc: [[__m256; 3]; M_R],
) -> [[__m256; 3]; M_R] {
    const PREFETCH_DIST: usize = 4;

    for t in steps {
        let b_row_ptr = b_panel_base.add(t * N_R);
        let a_row_ptr = a_pack_base.add(t * M_R);

        // A prefetch never faults, so the last rows need no guard.
        let pf_ptr = b_row_ptr.wrapping_add(PREFETCH_DIST * N_R) as *const i8;
        _mm_prefetch::<{ _MM_HINT_T0 }>(pf_ptr);
        _mm_prefetch::<{ _MM_HINT_T0 }>(pf_ptr.wrapping_add(64));

        let bv = [
            _mm256_loadu_ps(b_row_ptr),
            _mm256_loadu_ps(b_row_ptr.add(8)),
            _mm256_loadu_ps(b_row_ptr.add(16)),
        ];
        for (i, row) in acc[..M_EFF].iter_mut().enumerate() {
            let av = _mm256_broadcast_ss(&*a_row_ptr.add(i));
            for (sum, b) in row.iter_mut().zip(bv) {
                *sum = _mm256_fmadd_ps(b, av, *sum);
            }
        }
    }
    acc
}

/// # Safety
///
/// AVX2 and FMA are available and the two panels have equal depths.
/// The packed residues, the entry residues and the depth satisfy
/// [`crate::fp_small_f32::SchurTileFn`].
#[target_feature(enable = "avx2,fma")]
pub(crate) unsafe fn schur_tile(
    a: &[[f32; M_R]],
    b: &[[f32; N_R]],
    p: u16,
    sums: &mut [[u64; N_R]; M_R],
) {
    if p <= 251 {
        let pf = _mm256_set1_ps(f32::from(p));
        let inv = _mm256_set1_ps(1.0 / f32::from(p));
        let init = std::array::from_fn(|r| {
            std::array::from_fn(|v| {
                let words = sums[r].as_ptr().add(8 * v);
                let lo = _mm256_castsi256_ps(_mm256_loadu_si256(words.cast()));
                let hi = _mm256_castsi256_ps(_mm256_loadu_si256(words.add(4).cast()));
                // The low halves of eight words, in order after the lane permute.
                let low = _mm256_castps_si256(_mm256_shuffle_ps::<0b10_00_10_00>(lo, hi));
                _mm256_cvtepi32_ps(_mm256_permute4x64_epi64::<0b11_01_10_00>(low))
            })
        });
        let acc = accumulate_chunk::<M_R>(a.as_ptr().cast(), b.as_ptr().cast(), 0..a.len(), init);
        for (row, dst) in acc.iter().zip(sums) {
            for (&x, chunk) in row.iter().zip(dst.as_chunks_mut::<8>().0) {
                // Every sum is an exact integer below 2^24, so the floored
                // quotient is off by at most one in either direction.
                let q = _mm256_floor_ps(_mm256_mul_ps(x, inv));
                let mut r = _mm256_fnmadd_ps(q, pf, x);
                let low = _mm256_cmp_ps::<_CMP_LT_OQ>(r, _mm256_setzero_ps());
                r = _mm256_add_ps(r, _mm256_and_ps(low, pf));
                let high = _mm256_cmp_ps::<_CMP_GE_OQ>(r, pf);
                r = _mm256_sub_ps(r, _mm256_and_ps(high, pf));
                let words = _mm256_cvtps_epi32(r);
                let out = chunk.as_mut_ptr();
                _mm256_storeu_si256(
                    out.cast(),
                    _mm256_cvtepu32_epi64(_mm256_castsi256_si128(words)),
                );
                _mm256_storeu_si256(
                    out.add(4).cast(),
                    _mm256_cvtepu32_epi64(_mm256_extracti128_si256::<1>(words)),
                );
            }
        }
        return;
    }

    // The 4x3 f64 tile budgets the 16 ymm registers: 12 accumulators, 3 right
    // operands and 1 broadcast left operand. Two half-panels cover N_R.
    // Or-ing a word below 2^52 into the bias puts it in the significand.
    let bias = _mm256_set1_pd((1u64 << 52) as f64);
    let pd = _mm256_set1_pd(f64::from(p));
    let inv = _mm256_set1_pd(1.0 / f64::from(p));
    for offset in [0, N_R / 2] {
        let mut acc: [[__m256d; 3]; M_R] = std::array::from_fn(|r| {
            std::array::from_fn(|v| {
                let word = _mm256_loadu_si256(sums[r].as_ptr().add(offset + 4 * v).cast());
                _mm256_sub_pd(_mm256_or_pd(_mm256_castsi256_pd(word), bias), bias)
            })
        });
        for (left, right) in a.iter().zip(b) {
            let bv: [__m256d; 3] = std::array::from_fn(|v| {
                _mm256_cvtps_pd(_mm_loadu_ps(right.as_ptr().add(offset + 4 * v)))
            });
            for (row, x) in acc.iter_mut().zip(left) {
                // Broadcasting before widening keeps one temporary for all four rows.
                let av = _mm256_cvtps_pd(_mm_broadcast_ss(x));
                for (sum, b) in row.iter_mut().zip(bv) {
                    *sum = _mm256_fmadd_pd(av, b, *sum);
                }
            }
        }
        for (row, dst) in acc.iter().zip(&mut *sums) {
            for (v, &x) in row.iter().enumerate() {
                // Exact sums stay within 2^53, so the floored quotient is
                // off by at most one in either direction.
                let q = _mm256_floor_pd(_mm256_mul_pd(x, inv));
                let mut r = _mm256_fnmadd_pd(q, pd, x);
                let low = _mm256_cmp_pd::<_CMP_LT_OQ>(r, _mm256_setzero_pd());
                r = _mm256_add_pd(r, _mm256_and_pd(low, pd));
                let high = _mm256_cmp_pd::<_CMP_GE_OQ>(r, pd);
                r = _mm256_sub_pd(r, _mm256_and_pd(high, pd));
                let words = _mm256_castpd_si256(_mm256_xor_pd(_mm256_add_pd(bias, r), bias));
                _mm256_storeu_si256(dst.as_mut_ptr().add(offset + 4 * v).cast(), words);
            }
        }
    }
}

/// Route-A panel runner. Mirrors [`run_one_panel`] exactly through the
/// inner k-chunked FMA + i32-sum tower, then dispatches to
/// [`store_and_reduce_tile_route_a`] for the vectorized output reduction
/// instead of the scalar [`store_and_reduce_tile`].
///
/// # Safety
///
/// The host supports AVX2 and FMA. `M_EFF <= M_R`, `a_pack_f32` holds `M_R *
/// k` lanes, `b_packed` holds `k * N_R` lanes from `panel_off`, `n_eff <=
/// N_R`, and `c` holds the cells `(i_blk + r) * n + j_blk + j_off` for `r <
/// M_EFF` and `j_off < n_eff`. The references carry pointer validity and
/// exclusive access to `c`.
#[inline]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn run_one_panel_route_a<const M_EFF: usize>(
    a_pack_f32: &[f32],
    b_packed: &[f32],
    i_blk: usize,
    k: usize,
    n: usize,
    panel_off: usize,
    j_blk: usize,
    n_eff: usize,
    k_chunk: usize,
    reduce_every: usize,
    p_i32: i32,
    c: &mut [u8],
) {
    {
        let mut sum00 = _mm256_setzero_si256();
        let mut sum01 = _mm256_setzero_si256();
        let mut sum02 = _mm256_setzero_si256();
        let mut sum10 = _mm256_setzero_si256();
        let mut sum11 = _mm256_setzero_si256();
        let mut sum12 = _mm256_setzero_si256();
        let mut sum20 = _mm256_setzero_si256();
        let mut sum21 = _mm256_setzero_si256();
        let mut sum22 = _mm256_setzero_si256();
        let mut sum30 = _mm256_setzero_si256();
        let mut sum31 = _mm256_setzero_si256();
        let mut sum32 = _mm256_setzero_si256();

        let mut reduce_at = reduce_every;
        let mut t_blk = 0usize;
        while t_blk < k {
            if t_blk == reduce_at {
                reduce_tile_accumulators::<M_EFF>(
                    [
                        &mut sum00, &mut sum01, &mut sum02, &mut sum10, &mut sum11, &mut sum12,
                        &mut sum20, &mut sum21, &mut sum22, &mut sum30, &mut sum31, &mut sum32,
                    ],
                    p_i32,
                );
                reduce_at += reduce_every;
            }
            let t_end = (t_blk + k_chunk).min(k);

            let acc = accumulate_chunk::<M_EFF>(
                a_pack_f32.as_ptr(),
                b_packed.as_ptr().add(panel_off),
                t_blk..t_end,
                [[_mm256_setzero_ps(); 3]; M_R],
            );

            if M_EFF >= 1 {
                sum00 = _mm256_add_epi32(sum00, round_ps_to_epi32(acc[0][0]));
                sum01 = _mm256_add_epi32(sum01, round_ps_to_epi32(acc[0][1]));
                sum02 = _mm256_add_epi32(sum02, round_ps_to_epi32(acc[0][2]));
            }
            if M_EFF >= 2 {
                sum10 = _mm256_add_epi32(sum10, round_ps_to_epi32(acc[1][0]));
                sum11 = _mm256_add_epi32(sum11, round_ps_to_epi32(acc[1][1]));
                sum12 = _mm256_add_epi32(sum12, round_ps_to_epi32(acc[1][2]));
            }
            if M_EFF >= 3 {
                sum20 = _mm256_add_epi32(sum20, round_ps_to_epi32(acc[2][0]));
                sum21 = _mm256_add_epi32(sum21, round_ps_to_epi32(acc[2][1]));
                sum22 = _mm256_add_epi32(sum22, round_ps_to_epi32(acc[2][2]));
            }
            if M_EFF >= 4 {
                sum30 = _mm256_add_epi32(sum30, round_ps_to_epi32(acc[3][0]));
                sum31 = _mm256_add_epi32(sum31, round_ps_to_epi32(acc[3][1]));
                sum32 = _mm256_add_epi32(sum32, round_ps_to_epi32(acc[3][2]));
            }

            t_blk = t_end;
        }

        store_and_reduce_tile_route_a(
            sum00, sum01, sum02, sum10, sum11, sum12, sum20, sum21, sum22, sum30, sum31, sum32,
            M_EFF, n_eff, p_i32, i_blk, j_blk, n, c,
        );
    }
}

/// Pre-pack a `M_EFF`-row block of A into `[f32; M_R * k]` in interleaved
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
unsafe fn pack_a_block<const M_EFF: usize>(a: &[f32], i_blk: usize, k: usize, dst: &mut [f32]) {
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
/// Monomorphisation on `M_EFF` deletes the dead FMA / sum branches
/// for `m_eff < 4`, leaving the steady-state `M_EFF = 4` body with
/// exactly 12 FMAs per inner step.
///
/// `a_pack_f32` is the pre-packed A-row block: `M_R × k` f32 in
/// interleaved row-major (`a_pack_f32[t * M_R + i] = a[(i_blk + i) * k + t]`).
/// `b_packed` is the N-major B-panel buffer: `n_panels × k × N_R` f32;
/// `panel_off` and `n_eff` select the active panel slice.
///
/// # Safety
///
/// The host supports AVX2 and FMA. `M_EFF <= M_R`, `a_pack_f32` holds `M_R *
/// k` lanes, `b_packed` holds `k * N_R` lanes from `panel_off`, and `n_eff <=
/// N_R`. `c` is written through bounds-checked indexing; the references carry
/// pointer validity and exclusive access to it.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn run_one_panel<const M_EFF: usize>(
    a_pack_f32: &[f32],
    b_packed: &[f32],
    i_blk: usize,
    k: usize,
    n: usize,
    panel_off: usize,
    j_blk: usize,
    n_eff: usize,
    k_chunk: usize,
    reduce_every: usize,
    p_i32: i32,
    c: &mut [u8],
) {
    {
        let mut sum00 = _mm256_setzero_si256();
        let mut sum01 = _mm256_setzero_si256();
        let mut sum02 = _mm256_setzero_si256();
        let mut sum10 = _mm256_setzero_si256();
        let mut sum11 = _mm256_setzero_si256();
        let mut sum12 = _mm256_setzero_si256();
        let mut sum20 = _mm256_setzero_si256();
        let mut sum21 = _mm256_setzero_si256();
        let mut sum22 = _mm256_setzero_si256();
        let mut sum30 = _mm256_setzero_si256();
        let mut sum31 = _mm256_setzero_si256();
        let mut sum32 = _mm256_setzero_si256();

        let mut reduce_at = reduce_every;
        let mut t_blk = 0usize;
        while t_blk < k {
            if t_blk == reduce_at {
                reduce_tile_accumulators::<M_EFF>(
                    [
                        &mut sum00, &mut sum01, &mut sum02, &mut sum10, &mut sum11, &mut sum12,
                        &mut sum20, &mut sum21, &mut sum22, &mut sum30, &mut sum31, &mut sum32,
                    ],
                    p_i32,
                );
                reduce_at += reduce_every;
            }
            let t_end = (t_blk + k_chunk).min(k);

            let acc = accumulate_chunk::<M_EFF>(
                a_pack_f32.as_ptr(),
                b_packed.as_ptr().add(panel_off),
                t_blk..t_end,
                [[_mm256_setzero_ps(); 3]; M_R],
            );

            if M_EFF >= 1 {
                sum00 = _mm256_add_epi32(sum00, round_ps_to_epi32(acc[0][0]));
                sum01 = _mm256_add_epi32(sum01, round_ps_to_epi32(acc[0][1]));
                sum02 = _mm256_add_epi32(sum02, round_ps_to_epi32(acc[0][2]));
            }
            if M_EFF >= 2 {
                sum10 = _mm256_add_epi32(sum10, round_ps_to_epi32(acc[1][0]));
                sum11 = _mm256_add_epi32(sum11, round_ps_to_epi32(acc[1][1]));
                sum12 = _mm256_add_epi32(sum12, round_ps_to_epi32(acc[1][2]));
            }
            if M_EFF >= 3 {
                sum20 = _mm256_add_epi32(sum20, round_ps_to_epi32(acc[2][0]));
                sum21 = _mm256_add_epi32(sum21, round_ps_to_epi32(acc[2][1]));
                sum22 = _mm256_add_epi32(sum22, round_ps_to_epi32(acc[2][2]));
            }
            if M_EFF >= 4 {
                sum30 = _mm256_add_epi32(sum30, round_ps_to_epi32(acc[3][0]));
                sum31 = _mm256_add_epi32(sum31, round_ps_to_epi32(acc[3][1]));
                sum32 = _mm256_add_epi32(sum32, round_ps_to_epi32(acc[3][2]));
            }

            t_blk = t_end;
        }

        store_and_reduce_tile(
            sum00, sum01, sum02, sum10, sum11, sum12, sum20, sum21, sum22, sum30, sum31, sum32,
            M_EFF, n_eff, p_i32, i_blk, j_blk, n, c,
        );
    }
}

/// Largest whole number of f32 chunks that fits in an integer lane
/// alongside a reduced residue.
fn integer_reduction_interval(p: u8, k_chunk: usize, accumulator_max: u32) -> usize {
    let cap = crate::fp_small::dot_chunk_len(p, accumulator_max - u32::from(p - 1));
    cap / k_chunk * k_chunk
}

/// # Safety
///
/// The host supports AVX2 and `p` is an odd byte-lane prime.
#[target_feature(enable = "avx2")]
unsafe fn reduce_tile_accumulators<const ROWS: usize>(lanes: [&mut __m256i; M_R * 3], p: i32) {
    let mu = _mm256_set1_epi64x(((1u64 << 32) / p as u64) as i64);
    let modulus = _mm256_set1_epi32(p);
    for lane in lanes.into_iter().take(ROWS * 3) {
        *lane = super::fp_small::barrett_reduce_lane32(*lane, mu, modulus);
    }
}

/// Round-to-nearest f32 → i32 SIMD cast. Inputs in `[0, 2^24]` produce
/// exact integer i32 lanes.
///
/// # Safety
///
/// The host supports AVX2. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn round_ps_to_epi32(v: __m256) -> __m256i {
    let rounded = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(v);
    _mm256_cvtps_epi32(rounded)
}

/// Pack 8 reduced i32 lanes (each in `[0, p)`) into an 8-byte u8 array.
///
/// `_mm256_packus_epi32` and `_mm256_packus_epi16` pack per 128-bit half,
/// so a `vpermq` between them gathers `r[0..8]` into the low 128 bits.
///
/// # Safety
///
/// The host supports AVX2. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn pack_i32x8_to_u8(reduced: __m256i) -> [u8; 8] {
    // Step 1: pack 8 i32 → 16 u16 with duplication across 128-bit halves.
    let packed16 = _mm256_packus_epi32(reduced, reduced);
    // Step 2: 64-bit lane permute (3,1,2,0) → low 128 holds
    // [r[0..4] u16, r[4..8] u16] = r[0..8] u16 in order.
    //   imm[1:0] = 0  → new[0] = old[0] = r[0..4] u16
    //   imm[3:2] = 2  → new[1] = old[2] = r[4..8] u16
    //   imm[5:4] = 1  → new[2] = old[1] = r[0..4] u16 (unused)
    //   imm[7:6] = 3  → new[3] = old[3] = r[4..8] u16 (unused)
    // imm = 0b11_01_10_00 = 0xD8.
    let permuted = _mm256_permute4x64_epi64::<0xD8>(packed16);
    // Step 3: pack 16 u16 → 16 u8 (lane-wise per 128-bit half). The low
    // 128 holds 8 u16 = r[0..8]; the low 64 bits of the resulting u8
    // pack hold r[0..8] u8 (the high 64 of low 128 is a duplicate, which
    // we discard).
    let packed8 = _mm256_packus_epi16(permuted, permuted);
    let lower = _mm256_castsi256_si128(packed8);
    let mut out = [0u8; 16];
    _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, lower);
    [
        out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7],
    ]
}

/// Vectorized `store_and_reduce_tile` variant: applies
/// [`super::fp_small::barrett_reduce_lane32`] to each of the 12 i32
/// accumulator vectors before storing them, in place of the scalar `% p`
/// of [`store_and_reduce_tile`].
///
/// The integer lanes are reduced at intervals whose sum, including the
/// carried residue, fits in `u32`.
///
/// # Safety
///
/// The host supports AVX2. `1 <= m_eff <= M_R`, `n_eff <= N_R`, and `c` holds
/// the cells `(i_blk + r) * n + j_blk + j_off` for `r < m_eff` and `j_off <
/// n_eff`. The exclusive reference to `c` carries pointer validity.
#[inline]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn store_and_reduce_tile_route_a(
    sum00: __m256i,
    sum01: __m256i,
    sum02: __m256i,
    sum10: __m256i,
    sum11: __m256i,
    sum12: __m256i,
    sum20: __m256i,
    sum21: __m256i,
    sum22: __m256i,
    sum30: __m256i,
    sum31: __m256i,
    sum32: __m256i,
    m_eff: usize,
    n_eff: usize,
    p_i32: i32,
    i_blk: usize,
    j_blk: usize,
    n: usize,
    c: &mut [u8],
) {
    let p_u32 = p_i32 as u32;
    let mu32 = ((1u64 << 32) / p_u32 as u64) as u32;
    let mu_vec = _mm256_set1_epi64x(mu32 as i64);
    let p_vec = _mm256_set1_epi32(p_i32);

    /// # Safety
    ///
    /// `dst` is valid for writing `n_eff` bytes into a buffer the caller holds
    /// exclusively, `n_eff <= N_R`, and the host supports AVX2.
    #[inline(always)]
    unsafe fn write_row(
        s0: __m256i,
        s1: __m256i,
        s2: __m256i,
        mu_vec: __m256i,
        p_vec: __m256i,
        n_eff: usize,
        dst: *mut u8,
    ) {
        let r0 = super::fp_small::barrett_reduce_lane32(s0, mu_vec, p_vec);
        let r1 = super::fp_small::barrett_reduce_lane32(s1, mu_vec, p_vec);
        let r2 = super::fp_small::barrett_reduce_lane32(s2, mu_vec, p_vec);
        if n_eff == N_R {
            let b0 = pack_i32x8_to_u8(r0);
            let b1 = pack_i32x8_to_u8(r1);
            let b2 = pack_i32x8_to_u8(r2);
            core::ptr::copy_nonoverlapping(b0.as_ptr(), dst, 8);
            core::ptr::copy_nonoverlapping(b1.as_ptr(), dst.add(8), 8);
            core::ptr::copy_nonoverlapping(b2.as_ptr(), dst.add(16), 8);
        } else {
            // Partial trailing panel: materialise the 24 reduced lanes and
            // copy the first n_eff bytes.
            let mut scratch = [0u8; 24];
            let b0 = pack_i32x8_to_u8(r0);
            let b1 = pack_i32x8_to_u8(r1);
            let b2 = pack_i32x8_to_u8(r2);
            scratch[..8].copy_from_slice(&b0);
            scratch[8..16].copy_from_slice(&b1);
            scratch[16..24].copy_from_slice(&b2);
            core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst, n_eff);
        }
    }

    let c_base = c.as_mut_ptr();
    // Row 0 is always present (m_eff ≥ 1 callee precondition).
    write_row(
        sum00,
        sum01,
        sum02,
        mu_vec,
        p_vec,
        n_eff,
        c_base.add(i_blk * n + j_blk),
    );
    if m_eff >= 2 {
        write_row(
            sum10,
            sum11,
            sum12,
            mu_vec,
            p_vec,
            n_eff,
            c_base.add((i_blk + 1) * n + j_blk),
        );
    }
    if m_eff >= 3 {
        write_row(
            sum20,
            sum21,
            sum22,
            mu_vec,
            p_vec,
            n_eff,
            c_base.add((i_blk + 2) * n + j_blk),
        );
    }
    if m_eff >= 4 {
        write_row(
            sum30,
            sum31,
            sum32,
            mu_vec,
            p_vec,
            n_eff,
            c_base.add((i_blk + 3) * n + j_blk),
        );
    }
}

/// Store the 12 i32 SIMD accumulators of the `4 × 24` tile to scratch,
/// reduce modulo `p`, and write the canonical bytes into `c`.
///
/// # Safety
///
/// The host supports AVX2. The sums are values and `c` is written through
/// bounds-checked indexing, so no pointer or length condition applies; its
/// exclusive reference carries pointer validity.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn store_and_reduce_tile(
    sum00: __m256i,
    sum01: __m256i,
    sum02: __m256i,
    sum10: __m256i,
    sum11: __m256i,
    sum12: __m256i,
    sum20: __m256i,
    sum21: __m256i,
    sum22: __m256i,
    sum30: __m256i,
    sum31: __m256i,
    sum32: __m256i,
    m_eff: usize,
    n_eff: usize,
    p_i32: i32,
    i_blk: usize,
    j_blk: usize,
    n: usize,
    c: &mut [u8],
) {
    // Flat row-major scratch: 4 × 24 = 96 i32 lanes.
    let mut tile = [0i32; M_R * N_R];
    _mm256_storeu_si256(tile.as_mut_ptr() as *mut __m256i, sum00);
    _mm256_storeu_si256(tile.as_mut_ptr().add(8) as *mut __m256i, sum01);
    _mm256_storeu_si256(tile.as_mut_ptr().add(16) as *mut __m256i, sum02);
    if m_eff >= 2 {
        _mm256_storeu_si256(tile.as_mut_ptr().add(N_R) as *mut __m256i, sum10);
        _mm256_storeu_si256(tile.as_mut_ptr().add(N_R + 8) as *mut __m256i, sum11);
        _mm256_storeu_si256(tile.as_mut_ptr().add(N_R + 16) as *mut __m256i, sum12);
    }
    if m_eff >= 3 {
        _mm256_storeu_si256(tile.as_mut_ptr().add(2 * N_R) as *mut __m256i, sum20);
        _mm256_storeu_si256(tile.as_mut_ptr().add(2 * N_R + 8) as *mut __m256i, sum21);
        _mm256_storeu_si256(tile.as_mut_ptr().add(2 * N_R + 16) as *mut __m256i, sum22);
    }
    if m_eff >= 4 {
        _mm256_storeu_si256(tile.as_mut_ptr().add(3 * N_R) as *mut __m256i, sum30);
        _mm256_storeu_si256(tile.as_mut_ptr().add(3 * N_R + 8) as *mut __m256i, sum31);
        _mm256_storeu_si256(tile.as_mut_ptr().add(3 * N_R + 16) as *mut __m256i, sum32);
    }

    for i_off in 0..m_eff {
        for j_off in 0..n_eff {
            let v = tile[i_off * N_R + j_off].rem_euclid(p_i32);
            c[(i_blk + i_off) * n + (j_blk + j_off)] = v as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fp_small_f32::K_CHUNK_CAP;

    fn run_for_primes(test: impl Fn(u8)) {
        crate::contract::require(&[(
            "avx2+fma",
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        )]);
        for &p in &[3u8, 5, 7, 11, 13, 17, 31, 127, 251] {
            test(p);
        }
    }

    fn scalar_gemm(a: &[u8], bt: &[u8], m: usize, k: usize, n: usize, p: u8) -> Vec<u8> {
        let mut out = vec![0u8; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc: u64 = 0;
                for t in 0..k {
                    acc += a[i * k + t] as u64 * bt[j * k + t] as u64;
                }
                out[i * n + j] = (acc % p as u64) as u8;
            }
        }
        out
    }

    fn u8_to_f32(xs: &[u8]) -> Vec<f32> {
        xs.iter().map(|&b| b as f32).collect()
    }

    #[test]
    fn gemm_matches_scalar_small_shapes() {
        run_for_primes(|p| {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 1, 8),
                (1, 1, 24),
                (1, 1, 25),
                (4, 1, 24),
                (5, 1, 24),
                (1, 2, 24),
                (4, 64, 24),
                (8, 64, 48),
                (5, 65, 25),
                (4, 67, 17),
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} m={m} k={k} n={n}");
            }
        });
    }

    #[test]
    fn both_kernels_match_scalar_at_every_chunk_cap() {
        run_for_primes(|p| {
            let (m, k, n) = (5, 300, 25);
            let a: Vec<u8> = (0..(m * k) as u32)
                .map(|i| ((i * 17 + 1) % p as u32) as u8)
                .collect();
            let bt: Vec<u8> = (0..(n * k) as u32)
                .map(|i| ((i * 23 + 5) % p as u32) as u8)
                .collect();
            let (a_f, bt_f) = (u8_to_f32(&a), u8_to_f32(&bt));
            let want = scalar_gemm(&a, &bt, m, k, n, p);
            for cap in [1, 2, 267, 268, 269, usize::MAX] {
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, cap, &mut got) };
                assert_eq!(got, want, "p={p} cap={cap}");
                // SAFETY: as above.
                unsafe { fp_small_f32_gemm_route_a(&a_f, &bt_f, m, k, n, p, cap, &mut got) };
                assert_eq!(got, want, "route A p={p} cap={cap}");
            }
        });
    }

    #[test]
    fn both_integer_stage_intervals_match_their_bounds() {
        for p in crate::prime_batch_tests::BYTE_LANE_BOUNDARY_PRIMES {
            let residue = u32::from(p - 1);
            let product = residue * residue;
            let k_chunk = max_schur_depth(u16::from(p)).min(K_CHUNK_CAP);
            for lane_max in [i32::MAX as u32, u32::MAX] {
                let expected =
                    ((lane_max - residue) / (product * k_chunk as u32)) as usize * k_chunk;
                assert_eq!(integer_reduction_interval(p, k_chunk, lane_max), expected);
            }
        }
    }

    #[test]
    fn both_integer_stages_match_scalar_with_reduced_intervals() {
        crate::contract::require_detected("fp_small_f32::detect()", crate::fp_small_f32::detect());
        let k_chunk = 16;
        let reduce_every = 2 * k_chunk;
        let m = 5;
        for p in crate::prime_batch_tests::BYTE_LANE_BOUNDARY_PRIMES {
            for k in [reduce_every, reduce_every + 1, 3 * reduce_every] {
                let a = vec![f32::from(p - 1); m * k];
                for n in [1, 4] {
                    let bt = vec![f32::from(p - 1); n * k];
                    let mut out = vec![0; m * n];
                    for kernel in [fp_small_f32_gemm_chunked, fp_small_f32_gemm_route_a_chunked] {
                        out.fill(p);
                        // SAFETY: AVX2 and FMA are available, shapes match and the
                        // interval is two exact f32 chunks within either lane cap.
                        unsafe { kernel(&a, &bt, m, k, n, p, k_chunk, reduce_every, &mut out) };
                        assert_eq!(
                            out,
                            vec![(k % usize::from(p)) as u8; m * n],
                            "p={p}, k={k}, n={n}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn both_kernels_match_scalar_at_long_inner_dimensions() {
        let fns = crate::contract::require_detected(
            "fp_small_f32::detect()",
            crate::fp_small_f32::detect(),
        );
        let p = 251u8;
        let max_product = u32::from(p - 1).pow(2);
        let signed_cap = (i32::MAX as u32 / max_product) as usize;
        let unsigned_cap = (u32::MAX / max_product) as usize;
        for (kernel, cap) in [
            (fns.batch_gemm_fn, signed_cap),
            (fns.batch_gemm_route_a_fn, unsigned_cap),
        ] {
            for k in [cap, cap + 1, 3 * cap] {
                let a = vec![f32::from(p - 1); k];
                for n in [1, 4] {
                    let bt = vec![f32::from(p - 1); n * k];
                    let mut got = [0; 4];
                    kernel(&a, &bt, 1, k, n, p, K_CHUNK_CAP, &mut got[..n]);
                    assert_eq!(
                        got[..n],
                        [(k % usize::from(p)) as u8; 4][..n],
                        "cap={cap}, k={k}, n={n}"
                    );
                }
            }
        }
    }

    #[test]
    fn gemm_matches_scalar_k_chunk_boundary() {
        // k around `K_CHUNK_CAP` and `k_max(p=251)=268` boundaries.
        run_for_primes(|p| {
            for &k in &[
                63usize, 64, 65, 127, 128, 129, 134, 267, 268, 269, 512, 1023, 1024, 1025, 2047,
                2048,
            ] {
                let m = 4;
                let n = 24;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "p={p} k={k}");
            }
        });
    }

    #[test]
    fn gemm_matches_scalar_n_panel_boundary() {
        // n that is not a multiple of N_R = 24 → trailing partial panel.
        run_for_primes(|p| {
            for &n in &[1usize, 8, 23, 24, 25, 47, 48, 49, 95, 96, 97] {
                let m = 4;
                let k = 32;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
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
                let n = 24;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe { fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got) };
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
        let mut out: Vec<u8> = vec![];
        // SAFETY: AVX2 and FMA were detected above.
        unsafe { fp_small_f32_gemm(&[], &[], 0, 0, 0, 7, K_CHUNK_CAP, &mut out) };
        assert!(out.is_empty());
    }

    #[test]
    fn route_a_gemm_matches_scalar_small_shapes() {
        run_for_primes(|p| {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 1, 8),
                (1, 1, 24),
                (1, 1, 25),
                (4, 1, 24),
                (5, 1, 24),
                (1, 2, 24),
                (4, 64, 24),
                (8, 64, 48),
                (5, 65, 25),
                (4, 67, 17),
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_small_f32_gemm_route_a(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got)
                };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "route-A p={p} m={m} k={k} n={n}");
            }
        });
    }

    #[test]
    fn route_a_gemm_matches_scalar_k_chunk_boundary() {
        run_for_primes(|p| {
            for &k in &[
                63usize, 64, 65, 127, 128, 129, 134, 267, 268, 269, 512, 1023, 1024, 1025, 2047,
                2048,
            ] {
                let m = 4;
                let n = 24;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_small_f32_gemm_route_a(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got)
                };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "route-A p={p} k={k}");
            }
        });
    }

    #[test]
    fn route_a_gemm_matches_scalar_n_panel_boundary() {
        run_for_primes(|p| {
            for &n in &[1usize, 8, 23, 24, 25, 47, 48, 49, 95, 96, 97] {
                let m = 4;
                let k = 32;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_small_f32_gemm_route_a(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got)
                };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "route-A p={p} n={n}");
            }
        });
    }

    #[test]
    fn route_a_gemm_matches_scalar_m_partial() {
        run_for_primes(|p| {
            for &m in &[1usize, 2, 3, 5, 6, 7, 9] {
                let k = 32;
                let n = 24;
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_small_f32_gemm_route_a(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got)
                };
                let want = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, want, "route-A p={p} m={m}");
            }
        });
    }

    #[test]
    fn route_a_gemm_matches_scalar_zero_dims() {
        let avail = std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        crate::contract::require(&[("avx2+fma", avail)]);
        let mut out: Vec<u8> = vec![];
        // SAFETY: AVX2 and FMA were detected above.
        unsafe { fp_small_f32_gemm_route_a(&[], &[], 0, 0, 0, 7, K_CHUNK_CAP, &mut out) };
        assert!(out.is_empty());
    }

    #[test]
    fn route_a_gemm_matches_existing_candidate_f() {
        // Bit-exact parity between `fp_small_f32_gemm_route_a` and
        // `fp_small_f32_gemm` despite their different output-reduction
        // algorithm (SIMD Barrett vs scalar `% p`) and the destination-write
        // path (direct write vs scratch buffer).
        run_for_primes(|p| {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (4, 64, 24),
                (4, 256, 256),
                (16, 268, 48),
                (16, 1024, 96),
                (5, 65, 25),
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got_route_a = vec![0u8; m * n];
                let mut got_existing = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2 and FMA.
                unsafe {
                    fp_small_f32_gemm_route_a(
                        &a_f,
                        &bt_f,
                        m,
                        k,
                        n,
                        p,
                        K_CHUNK_CAP,
                        &mut got_route_a,
                    );
                    fp_small_f32_gemm(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got_existing);
                };
                assert_eq!(
                    got_route_a, got_existing,
                    "route-A vs Candidate F parity p={p} m={m} k={k} n={n}"
                );
            }
        });
    }
}

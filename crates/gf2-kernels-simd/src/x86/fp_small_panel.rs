//! AVX2 pure-integer panelized GEMM kernel for small `Fp<P>` with `P <= 251`,
//! in the style of `@/citation/GotoGeijn2008` and `@/citation/VanZee2015`. B is
//! packed into `NR`-wide panels and each `MR`-row block of A into
//! pair-broadcast words for a `_mm256_madd_epi16` micro-kernel.
//!
//! # Safety
//!
//! All public functions are `unsafe`: callers must ensure AVX2 is available at
//! runtime, `p` is an odd prime in `[3, 251]`, and all input bytes are
//! canonical (`< p`).

#![allow(clippy::too_many_arguments)]

use core::arch::x86_64::*;

/// Inner register tile: rows of A.
pub(crate) const MR: usize = 4;

/// Inner register tile: columns of output (3 × 8-lane i32 sub-tiles).
pub(crate) const NR: usize = 24;

pub use crate::fp_small_panel::KC;

/// Pair-steps a u32 accumulator lane absorbs between reductions: a reduced
/// lane holds at most `p − 1` and each pair-step adds at most `2 · (p − 1)²`,
/// so `250 + 34 359 · 125 000 < 2³²` at `p = 251`.
const REDUCE_PAIRS: usize = (u32::MAX as usize - 250) / (2 * 250 * 250);

const _: () = assert!(KC / 2 <= REDUCE_PAIRS);

/// Whole-GEMM panelized integer kernel for canonical-byte `Fp<P>`
/// operands with `P <= 251`.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] * bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`. Inputs `a` and `bt` carry
/// canonical bytes (value `< p`); `bt` is the row-major transpose
/// of B (length `n * k`, so row `j` holds column `j` of B).
///
/// # Safety
///
/// Caller must ensure AVX2 is available at runtime, `p ∈ [3, 251]`
/// is an odd prime, and all input bytes are canonical (`< p`).
///
/// The shape assertions bound every access, and the slice references carry
/// pointer validity and exclusive access to `c`.
///
/// # Panics
///
/// Panics if any slice length disagrees with `m`, `k`, `n`.
#[target_feature(enable = "avx2")]
pub unsafe fn fp_small_panel_gemm(
    a: &[u8],
    bt: &[u8],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    c: &mut [u8],
) {
    fp_small_panel_gemm_chunked(a, bt, m, k, n, p, REDUCE_PAIRS, c);
}

/// # Safety
///
/// As [`fp_small_panel_gemm`], with `reduce_pairs` in `KC / 2..=REDUCE_PAIRS`.
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn fp_small_panel_gemm_chunked(
    a: &[u8],
    bt: &[u8],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    reduce_pairs: usize,
    c: &mut [u8],
) {
    assert_eq!(a.len(), m * k, "fp_small_panel_gemm: a shape");
    assert_eq!(bt.len(), n * k, "fp_small_panel_gemm: bt shape");
    assert_eq!(c.len(), m * n, "fp_small_panel_gemm: c shape");

    if m == 0 || k == 0 || n == 0 {
        // The empty sum over `k` is zero.
        c.fill(0);
        return;
    }

    // mu32 = ⌊2³² / p⌋ for `barrett_reduce_lane32`.
    let p_u32 = p as u32;
    let mu32 = ((1u64 << 32) / p_u32 as u64) as u32;
    let mu_vec = _mm256_set1_epi64x(mu32 as i64);
    let p_vec32 = _mm256_set1_epi32(p_u32 as i32);

    let n_panels = n.div_ceil(NR);

    // Pre-pack B into NR-major panels. Layout per panel: a flat byte
    // strip of length `kc_total · NR` bytes, where `kc_total` is the
    // padded k length to an even pair (handled below). For each
    // t-pair `(t, t+1)` within the panel and each j_off in
    // `0..n_eff`, two adjacent bytes hold b[t, j_blk+j_off] and
    // b[t+1, j_blk+j_off]. The last pair (if k is odd) zero-pads
    // the upper byte so the inner kernel never reads past k.
    let k_padded = if k.is_multiple_of(2) { k } else { k + 1 };
    let panel_bytes = k_padded * NR;
    let mut b_packed: Vec<u8> = vec![0u8; n_panels * panel_bytes];
    for panel_idx in 0..n_panels {
        let j_blk = panel_idx * NR;
        let j_end = (j_blk + NR).min(n);
        let n_eff = j_end - j_blk;
        let panel_off = panel_idx * panel_bytes;
        let mut t = 0usize;
        while t < k {
            let t_pair_idx = t / 2;
            let dst_pair_off = panel_off + t_pair_idx * NR * 2;
            for j_off in 0..n_eff {
                let b_at_t = bt[(j_blk + j_off) * k + t];
                b_packed[dst_pair_off + j_off * 2] = b_at_t;
            }
            if t + 1 < k {
                for j_off in 0..n_eff {
                    let b_at_t1 = bt[(j_blk + j_off) * k + t + 1];
                    b_packed[dst_pair_off + j_off * 2 + 1] = b_at_t1;
                }
            }
            // Slack columns (j_off ≥ n_eff): left zero by the
            // initial `vec![0u8; …]`, contributing zero to the inner
            // MAC — output cells in the slack columns are written
            // but the caller only reads the first `n_eff` slots.
            t += 2;
        }
    }

    let m_full = m - (m % MR);
    let mut i_blk = 0usize;
    while i_blk < m_full {
        run_one_m_block::<4>(
            a,
            &b_packed,
            i_blk,
            k,
            n,
            panel_bytes,
            n_panels,
            k_padded,
            reduce_pairs,
            mu_vec,
            p_vec32,
            c,
        );
        i_blk += MR;
    }
    if i_blk < m {
        let m_eff = m - i_blk;
        match m_eff {
            1 => run_one_m_block::<1>(
                a,
                &b_packed,
                i_blk,
                k,
                n,
                panel_bytes,
                n_panels,
                k_padded,
                reduce_pairs,
                mu_vec,
                p_vec32,
                c,
            ),
            2 => run_one_m_block::<2>(
                a,
                &b_packed,
                i_blk,
                k,
                n,
                panel_bytes,
                n_panels,
                k_padded,
                reduce_pairs,
                mu_vec,
                p_vec32,
                c,
            ),
            3 => run_one_m_block::<3>(
                a,
                &b_packed,
                i_blk,
                k,
                n,
                panel_bytes,
                n_panels,
                k_padded,
                reduce_pairs,
                mu_vec,
                p_vec32,
                c,
            ),
            _ => unreachable!(),
        }
    }
}

/// Pack one MR-row block of A into the pair-broadcast u32 format.
///
/// `dst` is a `Vec<u32>` of length `MR * (k_padded / 2)`; the layout
/// matches the inner-kernel access pattern
/// `a_pack32[(t/2) * MR + i] = (a[i,t+1] << 16) | a[i,t]`.
///
/// # Safety
///
/// The host supports AVX2. Every access is bounds-checked through references
/// that carry pointer validity and exclusive access to `dst`, so no length
/// condition applies.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn pack_a_block<const M_EFF: usize>(
    a: &[u8],
    i_blk: usize,
    k: usize,
    k_padded: usize,
    dst: &mut [u32],
) {
    debug_assert!(M_EFF <= MR);
    debug_assert_eq!(dst.len(), MR * (k_padded / 2));
    // Zero-init: slack pair-positions (t ≥ k) and slack rows
    // (i ≥ M_EFF) must read as zero in the inner kernel.
    for slot in dst.iter_mut() {
        *slot = 0;
    }
    let mut t = 0usize;
    while t < k {
        let t_pair = t / 2;
        let dst_base = t_pair * MR;
        let a_base = i_blk * k + t;
        // Rows `M_EFF..MR` stay zero.
        if M_EFF >= 1 {
            let lo = a[a_base] as u32;
            let hi = if t + 1 < k { a[a_base + 1] as u32 } else { 0 };
            dst[dst_base] = lo | (hi << 16);
        }
        if M_EFF >= 2 {
            let lo = a[a_base + k] as u32;
            let hi = if t + 1 < k {
                a[a_base + k + 1] as u32
            } else {
                0
            };
            dst[dst_base + 1] = lo | (hi << 16);
        }
        if M_EFF >= 3 {
            let lo = a[a_base + 2 * k] as u32;
            let hi = if t + 1 < k {
                a[a_base + 2 * k + 1] as u32
            } else {
                0
            };
            dst[dst_base + 2] = lo | (hi << 16);
        }
        if M_EFF >= 4 {
            let lo = a[a_base + 3 * k] as u32;
            let hi = if t + 1 < k {
                a[a_base + 3 * k + 1] as u32
            } else {
                0
            };
            dst[dst_base + 3] = lo | (hi << 16);
        }
        t += 2;
    }
}

/// Drives all n-panels for one MR-row block of A.
///
/// # Safety
///
/// As [`run_one_panel`] for each of the `n_panels` panels: `b_packed` holds
/// `n_panels * panel_bytes` bytes with `panel_bytes == k_padded * NR`, and `c`
/// holds rows `i_blk..i_blk + M_EFF` of width `n`.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn run_one_m_block<const M_EFF: usize>(
    a: &[u8],
    b_packed: &[u8],
    i_blk: usize,
    k: usize,
    n: usize,
    panel_bytes: usize,
    n_panels: usize,
    k_padded: usize,
    reduce_pairs: usize,
    mu_vec: __m256i,
    p_vec32: __m256i,
    c: &mut [u8],
) {
    // Pack the A block once and reuse across every n-panel.
    let mut a_pack32: Vec<u32> = vec![0u32; MR * (k_padded / 2)];
    pack_a_block::<M_EFF>(a, i_blk, k, k_padded, &mut a_pack32);

    for panel_idx in 0..n_panels {
        let j_blk = panel_idx * NR;
        let j_end = (j_blk + NR).min(n);
        let n_eff = j_end - j_blk;
        let panel_off = panel_idx * panel_bytes;
        run_one_panel::<M_EFF>(
            &a_pack32,
            b_packed,
            panel_off,
            i_blk,
            n,
            j_blk,
            n_eff,
            k_padded,
            reduce_pairs,
            mu_vec,
            p_vec32,
            c,
        );
    }
}

/// Compute one MR×NR output tile (for one MR-row block × one n-panel).
///
/// Steps through the k-axis in pair-of-rows increments, blocked by
/// `KC / 2` pair-steps per cache chunk. The 12 u32 SIMD accumulators are
/// reduced mod p before a chunk that would take them past
/// `reduce_pairs` pair-steps, and after the last chunk they are reduced
/// and packed to u8 output bytes.
///
/// # Safety
///
/// The host supports AVX2. `M_EFF <= MR`, `a_pack32` holds `MR * (k_padded /
/// 2)` lanes, `b_packed` holds `k_padded * NR` bytes from `panel_off`, `n_eff
/// <= NR`, and `c` holds the cells `(i_blk + r) * n + j_blk + j_off` for `r <
/// M_EFF` and `j_off < n_eff`. The references carry pointer validity and
/// exclusive access to `c`.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn run_one_panel<const M_EFF: usize>(
    a_pack32: &[u32],
    b_packed: &[u8],
    panel_off: usize,
    i_blk: usize,
    n: usize,
    j_blk: usize,
    n_eff: usize,
    k_padded: usize,
    reduce_pairs: usize,
    mu_vec: __m256i,
    p_vec32: __m256i,
    c: &mut [u8],
) {
    // 12 u32 SIMD accumulators (one per output sub-tile cell).
    let mut acc00 = _mm256_setzero_si256();
    let mut acc01 = _mm256_setzero_si256();
    let mut acc02 = _mm256_setzero_si256();
    let mut acc10 = _mm256_setzero_si256();
    let mut acc11 = _mm256_setzero_si256();
    let mut acc12 = _mm256_setzero_si256();
    let mut acc20 = _mm256_setzero_si256();
    let mut acc21 = _mm256_setzero_si256();
    let mut acc22 = _mm256_setzero_si256();
    let mut acc30 = _mm256_setzero_si256();
    let mut acc31 = _mm256_setzero_si256();
    let mut acc32 = _mm256_setzero_si256();

    let total_pairs = k_padded / 2;
    let kc_pairs = KC / 2;
    let a_pack_base = a_pack32.as_ptr();
    let b_pack_base = b_packed.as_ptr().add(panel_off);

    // Prefetch distance in t-pairs ahead of the live row. Each t-pair
    // reads `NR · 2 = 48` bytes from b_pack; 4 t-pairs ahead = 192 B =
    // 3 cache lines.
    const PREFETCH_DIST_PAIRS: usize = 4;

    let mut t_pair = 0usize;
    let mut pairs_since_reduce = 0usize;
    while t_pair < total_pairs {
        let chunk_end = (t_pair + kc_pairs).min(total_pairs);
        if pairs_since_reduce + (chunk_end - t_pair) > reduce_pairs {
            for acc in [
                &mut acc00, &mut acc01, &mut acc02, &mut acc10, &mut acc11, &mut acc12, &mut acc20,
                &mut acc21, &mut acc22, &mut acc30, &mut acc31, &mut acc32,
            ] {
                *acc = super::fp_small::barrett_reduce_lane32(*acc, mu_vec, p_vec32);
            }
            pairs_since_reduce = 0;
        }
        pairs_since_reduce += chunk_end - t_pair;
        let prefetch_end = chunk_end.saturating_sub(PREFETCH_DIST_PAIRS);

        for tp in t_pair..chunk_end {
            if tp < prefetch_end {
                let pf_ptr = b_pack_base.add((tp + PREFETCH_DIST_PAIRS) * NR * 2) as *const i8;
                _mm_prefetch::<{ _MM_HINT_T0 }>(pf_ptr);
            }

            // Load 3 b-pair sub-tiles (each 16 bytes → 16 u16 lanes).
            // Layout per pair: 48 bytes total starting at offset tp * 48.
            let b_pair_ptr = b_pack_base.add(tp * NR * 2);
            let b0 = _mm256_cvtepu8_epi16(_mm_loadu_si128(b_pair_ptr as *const __m128i));
            let b1 = _mm256_cvtepu8_epi16(_mm_loadu_si128(b_pair_ptr.add(16) as *const __m128i));
            let b2 = _mm256_cvtepu8_epi16(_mm_loadu_si128(b_pair_ptr.add(32) as *const __m128i));

            // Broadcast each row's pair-of-bytes as 16 u16 lanes.
            // a_pack32[tp * MR + i] holds (a[i, t+1] as u32) << 16 | a[i, t]
            // — interpreting as 16 u16 lanes via _mm256_set1_epi32 puts
            // the pair `[lo, hi]` into u16 lanes [0, 1], repeated 8 times.
            let a_row_ptr = a_pack_base.add(tp * MR);

            if M_EFF >= 1 {
                let a0 = _mm256_set1_epi32(*a_row_ptr as i32);
                acc00 = _mm256_add_epi32(acc00, _mm256_madd_epi16(a0, b0));
                acc01 = _mm256_add_epi32(acc01, _mm256_madd_epi16(a0, b1));
                acc02 = _mm256_add_epi32(acc02, _mm256_madd_epi16(a0, b2));
            }
            if M_EFF >= 2 {
                let a1 = _mm256_set1_epi32(*a_row_ptr.add(1) as i32);
                acc10 = _mm256_add_epi32(acc10, _mm256_madd_epi16(a1, b0));
                acc11 = _mm256_add_epi32(acc11, _mm256_madd_epi16(a1, b1));
                acc12 = _mm256_add_epi32(acc12, _mm256_madd_epi16(a1, b2));
            }
            if M_EFF >= 3 {
                let a2 = _mm256_set1_epi32(*a_row_ptr.add(2) as i32);
                acc20 = _mm256_add_epi32(acc20, _mm256_madd_epi16(a2, b0));
                acc21 = _mm256_add_epi32(acc21, _mm256_madd_epi16(a2, b1));
                acc22 = _mm256_add_epi32(acc22, _mm256_madd_epi16(a2, b2));
            }
            if M_EFF >= 4 {
                let a3 = _mm256_set1_epi32(*a_row_ptr.add(3) as i32);
                acc30 = _mm256_add_epi32(acc30, _mm256_madd_epi16(a3, b0));
                acc31 = _mm256_add_epi32(acc31, _mm256_madd_epi16(a3, b1));
                acc32 = _mm256_add_epi32(acc32, _mm256_madd_epi16(a3, b2));
            }
        }
        t_pair = chunk_end;
    }

    let reduced = [
        super::fp_small::barrett_reduce_lane32(acc00, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc01, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc02, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc10, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc11, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc12, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc20, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc21, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc22, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc30, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc31, mu_vec, p_vec32),
        super::fp_small::barrett_reduce_lane32(acc32, mu_vec, p_vec32),
    ];

    // For each output row in the tile, pack the 3 × 8-i32 sub-tiles
    // into 24 contiguous u8 bytes and write into `c`. Slack
    // columns (`j ≥ n_eff`) are not written.
    for i_off in 0..M_EFF {
        let row_acc0 = reduced[i_off * 3];
        let row_acc1 = reduced[i_off * 3 + 1];
        let row_acc2 = reduced[i_off * 3 + 2];
        let bytes0 = super::fp_small_f32::pack_i32x8_to_u8(row_acc0);
        let bytes1 = super::fp_small_f32::pack_i32x8_to_u8(row_acc1);
        let bytes2 = super::fp_small_f32::pack_i32x8_to_u8(row_acc2);
        let c_row_base = (i_blk + i_off) * n + j_blk;
        for j_off in 0..n_eff {
            let src = if j_off < 8 {
                bytes0[j_off]
            } else if j_off < 16 {
                bytes1[j_off - 8]
            } else {
                bytes2[j_off - 16]
            };
            *c.get_unchecked_mut(c_row_base + j_off) = src;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn run_for_primes(test: impl Fn(u8)) {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        for &p in &[3u8, 5, 7, 11, 13, 17, 31, 127, 251] {
            test(p);
        }
    }

    #[test]
    fn panel_reduction_cap_matches_the_worst_prime_bound() {
        let residue = 251u64 - 1;
        assert_eq!(
            REDUCE_PAIRS as u64,
            (u64::from(u32::MAX) - residue) / (2 * residue * residue)
        );
    }

    #[test]
    fn panel_gemm_matches_scalar_with_reduced_pair_cap() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let cap = KC / 2;
        let m = 5;
        for p in crate::prime_batch_tests::BYTE_LANE_BOUNDARY_PRIMES {
            for k in [2 * cap, 2 * cap + 1, 6 * cap] {
                let a = vec![p - 1; m * k];
                for n in [1, 4] {
                    let bt = vec![p - 1; n * k];
                    let mut out = vec![0; m * n];
                    // SAFETY: AVX2 is available and the pair cap lies in KC / 2..=REDUCE_PAIRS.
                    unsafe { fp_small_panel_gemm_chunked(&a, &bt, m, k, n, p, cap, &mut out) };
                    assert_eq!(
                        out,
                        vec![(k % usize::from(p)) as u8; m * n],
                        "p={p}, k={k}, n={n}"
                    );
                }
            }
        }
    }

    #[test]
    fn panel_gemm_matches_scalar_at_boundary_shapes() {
        run_for_primes(|p| {
            let cases: &[(usize, usize, usize)] = &[
                (1, 1, 1),
                (1, 4, 4),
                (3, 5, 7),
                (4, 64, 24),
                (8, 64, 32),
                (4, 65, 25),   // odd k → pair tail
                (4, 255, 24),  // KC-1
                (4, 256, 24),  // exact KC
                (4, 257, 24),  // KC+1 → 2 KC chunks
                (4, 512, 48),  // 2 KC chunks × 2 panels
                (1, 256, 256), // m=1 partial row
                (2, 256, 256), // m=2 partial row
                (3, 256, 256), // m=3 partial row
                (5, 256, 256), // 4 + 1
                (9, 64, 32),
                (16, 134, 16),
                (16, 134, 24),
                (4, 256, 256),
                (4, 1024, 1024),
            ];
            for &(m, k, n) in cases {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2.
                unsafe { fp_small_panel_gemm(&a, &bt, m, k, n, p, &mut got) };
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} m={m} k={k} n={n}");
            }
        });
    }

    #[test]
    fn panel_gemm_n_boundary_sweep() {
        run_for_primes(|p| {
            // Boundary n values around the NR = 24 panel width.
            let m = 4;
            let k = 64;
            for &n in &[
                1usize, 8, 15, 16, 17, 23, 24, 25, 47, 48, 49, 63, 64, 65, 95, 96, 97, 121,
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 11 + 7) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 19 + 3) % p as u32) as u8)
                    .collect();
                let mut got = vec![0u8; m * n];
                // SAFETY: `run_for_primes` runs this closure only after
                // detecting AVX2.
                unsafe { fp_small_panel_gemm(&a, &bt, m, k, n, p, &mut got) };
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} n={n}");
            }
        });
    }

    #[test]
    fn panel_gemm_handles_zero_dims() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let a: Vec<u8> = vec![];
        let bt: Vec<u8> = vec![];
        let mut out: Vec<u8> = vec![];
        // SAFETY: AVX2 was detected above.
        unsafe { fp_small_panel_gemm(&a, &bt, 0, 0, 0, 7, &mut out) };
        assert!(out.is_empty());
    }
}

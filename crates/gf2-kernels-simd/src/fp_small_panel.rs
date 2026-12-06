//! AVX2 pure-integer panelized GEMM kernel for small `Fp<P>` with `P <= 251`,
//! after `@/citation/GotoGeijn2008`, `@/citation/VanZee2015` and
//! `@/citation/Amd2020`: the safe wrapper layer over
//! `crate::x86::fp_small_panel`, operating on canonical bytes (each element in
//! `[0, p)`). [`detect`] returns `None` without AVX2.

/// L1d blocking factor used by the byte-lane panel selectors.
pub const KC: usize = 256;

/// Left rows sharing one packed right load.
pub const MR: usize = 4;
/// Output cells in an AVX2 vector of 32-bit accumulators.
pub const LANES: usize = 8;
/// Output columns in the full register tile.
pub const NR: usize = 3 * LANES;

/// Computes a tile from inner pairs. The left operand holds `MR` rows of
/// successive residue pairs, as [`pack_pairs`] writes them, each row as long
/// as the inner depth. For each inner pair the right panel holds `groups`
/// vectors of interleaved byte pairs, one per output lane.
/// The first `groups * LANES` columns of each returned row contain the sums
/// modulo `p`. An odd final inner pair needs a zero high term. Discard
/// unused output rows and columns when the tile is partial.
/// All residues must be below the odd prime `p` in `3..=251`.
///
/// # Panics
///
/// Panics for a group count outside `1..=NR/LANES`, operand lengths that
/// disagree with one depth, or a modulus outside `3..=251`.
pub type PackedTileFn = fn(&[[u16; 2]], &[[u8; 2 * LANES]], usize, u8) -> [[u8; NR]; MR];

/// Narrows one left row through `word` into the residue pairs of a
/// [`PackedTileFn`] row, with a zero high term in an odd final pair.
///
/// # Panics
///
/// Panics unless `dst.len() == row.len().div_ceil(2)`.
pub fn pack_pairs<T: Copy>(row: &[T], word: impl Fn(T) -> u16, dst: &mut [[u16; 2]]) {
    assert_eq!(dst.len(), row.len().div_ceil(2), "pack_pairs: dst shape");
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was detected at runtime.
        unsafe { crate::x86::fp_small_panel::pack_pairs_avx2(row, word, dst) };
        return;
    }
    narrow(row, word, dst);
}

#[inline(always)]
pub(crate) fn narrow<T: Copy>(row: &[T], word: impl Fn(T) -> u16, dst: &mut [[u16; 2]]) {
    let flat = dst.as_flattened_mut();
    for (narrow, &wide) in flat.iter_mut().zip(row) {
        *narrow = word(wide);
    }
    flat[row.len()..].fill(0);
}

/// Whole-GEMM panelized integer kernel signature for `Fp<P>` with
/// `P <= 251`.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] * bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`. Inputs are canonical bytes
/// (`< p`); outputs are canonical bytes (`< p`). `bt` is the
/// row-major transpose of B (length `n · k`, so row `j` holds
/// column `j` of B).
///
/// `p` is an odd prime in `[3, 251]`. Every `k` is supported: the u32
/// accumulators are reduced mod `p` between `k` chunks before they can
/// overflow.
///
/// # Panics
///
/// Panics unless `a.len() == m * k`, `bt.len() == n * k` and
/// `c.len() == m * n`.
pub type SmallPrimePanelGemmFn = fn(&[u8], &[u8], usize, usize, usize, u8, &mut [u8]);

/// Bundle of small-prime panelized integer GEMM operations.
///
/// Populated at runtime by [`detect`] when AVX2 is available. The prime `p`
/// is a runtime argument.
#[derive(Copy, Clone)]
pub struct SmallPrimePanelFns {
    /// Panelized whole-GEMM kernel for canonical-byte `Fp<P>` operands with
    /// `P ≤ 251`.
    pub batch_gemm_fn: SmallPrimePanelGemmFn,
    /// Kernel for already packed inner pairs.
    pub packed_tile_fn: PackedTileFn,
}

/// Detect and return the best available small-prime panelized integer
/// GEMM kernel.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks
/// AVX2.
pub fn detect() -> Option<SmallPrimePanelFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<SmallPrimePanelFns> {
    use std::arch::is_x86_feature_detected;
    if is_x86_feature_detected!("avx2") {
        Some(SmallPrimePanelFns {
            batch_gemm_fn: batch_gemm_safe,
            packed_tile_fn: packed_tile_safe,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn packed_tile_safe(a: &[[u16; 2]], b: &[[u8; 2 * LANES]], groups: usize, p: u8) -> [[u8; NR]; MR] {
    assert!((3..=251).contains(&p));
    assert!(
        (1..=NR / LANES).contains(&groups),
        "fp_small_packed_tile: invalid vector group count"
    );
    let depth = a.len() / MR;
    crate::entry_check::assert_shape("fp_small_packed_tile", "a", a.len(), MR, depth);
    crate::entry_check::assert_shape("fp_small_packed_tile", "b", b.len(), depth, groups);
    // SAFETY: detect_x86 installs this function only on AVX2. Each group
    // has a full 16-byte load and each of the MR rows holds every pair.
    unsafe { crate::x86::fp_small_panel::packed_tile(a, b, groups, p) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_gemm_safe(a: &[u8], bt: &[u8], m: usize, k: usize, n: usize, p: u8, c: &mut [u8]) {
    crate::entry_check::assert_shape("fp_small_panel_gemm", "a", a.len(), m, k);
    crate::entry_check::assert_shape("fp_small_panel_gemm", "bt", bt.len(), n, k);
    crate::entry_check::assert_shape("fp_small_panel_gemm", "c", c.len(), m, n);
    // SAFETY: `detect_x86` only returns this pointer when AVX2 is available
    // at runtime. The assertions above keep the shape products from wrapping
    // in the kernel's own length assertions.
    unsafe { crate::x86::fp_small_panel::fp_small_panel_gemm(a, bt, m, k, n, p, c) }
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
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            assert!(fns.is_none());
        }
    }

    #[test]
    fn safe_wrapper_matches_scalar_gemm() {
        let fns = crate::contract::require_detected("fp_small_panel::detect()", detect());
        for &p in &[7u8, 31, 127, 251] {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 4, 4),
                (3, 5, 7),
                (4, 64, 24),
                (8, 64, 32),
                (16, 134, 16),
                (16, 134, 24),
                (4, 65, 25),
                (4, 256, 256),
                (4, 257, 24),
                (4, 1024, 1024),
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let mut got = vec![0u8; m * n];
                (fns.batch_gemm_fn)(&a, &bt, m, k, n, p, &mut got);
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} m={m} k={k} n={n}");
            }
        }
    }

    #[test]
    fn safe_wrapper_matches_scalar_past_u32_accumulator_bound() {
        // All-`(p − 1)` operands maximise every lane: `k · (p − 1)²` first
        // exceeds `u32::MAX` at `k = 68 720` for `p = 251`.
        let fns = crate::contract::require_detected("fp_small_panel::detect()", detect());
        let (m, n) = (5usize, 25usize);
        for &p in &[127u8, 251] {
            for &k in &[68_719usize, 68_720, 137_441] {
                let a = vec![p - 1; m * k];
                let bt = vec![p - 1; n * k];
                let mut got = vec![0u8; m * n];
                (fns.batch_gemm_fn)(&a, &bt, m, k, n, p, &mut got);
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} m={m} k={k} n={n}");
            }
        }
    }

    #[test]
    fn pack_pairs_narrows_rows_and_zero_pads_odd_lengths() {
        for len in [0usize, 1, 63, 64, 65] {
            let row: Vec<u64> = (0..len as u64)
                .map(|i| (1 << 40) | (i * 97 % 251))
                .collect();
            let expected: Vec<u16> = row
                .iter()
                .map(|&w| w as u16)
                .chain((len % 2 == 1).then_some(0))
                .collect();
            let mut dispatched = vec![[u16::MAX; 2]; len.div_ceil(2)];
            pack_pairs(&row, |w| w as u16, &mut dispatched);
            assert_eq!(dispatched.as_flattened(), expected, "len={len}");
            let mut scalar = vec![[u16::MAX; 2]; len.div_ceil(2)];
            narrow(&row, |w| w as u16, &mut scalar);
            assert_eq!(scalar, dispatched, "len={len}");
        }
    }

    #[test]
    #[should_panic(expected = "pack_pairs: dst shape")]
    fn pack_pairs_rejects_a_short_destination() {
        pack_pairs(&[1u64, 2, 3], |w| w as u16, &mut [[0; 2]]);
    }

    #[test]
    fn safe_wrapper_handles_zero_dims() {
        let fns = crate::contract::require_detected("fp_small_panel::detect()", detect());
        let a: Vec<u8> = vec![];
        let bt: Vec<u8> = vec![];
        let mut out: Vec<u8> = vec![];
        (fns.batch_gemm_fn)(&a, &bt, 0, 0, 0, 7, &mut out);
        assert!(out.is_empty());
    }
}

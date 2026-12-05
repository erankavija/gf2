//! Pair packing for the GF(251) integer panel.

use super::{build_small_prime_tables, Fp, RightOperand};
use crate::tuning::{self, SkinnyOutputGemm, SkinnyOutputParams};
use gf2_kernels_simd::fp_small_panel::{PackedTileFn, LANES, MR, NR};

pub(super) fn fits(k: usize, n: usize) -> bool {
    use std::alloc::Layout;
    let depth = k.div_ceil(2);
    Layout::array::<[u32; MR]>(depth).is_ok()
        && depth
            .checked_mul(n.div_ceil(LANES))
            .is_some_and(|len| Layout::array::<[u8; 2 * LANES]>(len).is_ok())
}

pub(super) fn admitted(shape: (usize, usize, usize), options: SkinnyOutputGemm) -> bool {
    let (_, k, _) = shape;
    let caches = tuning::host_caches();
    tuning::admit_skinny_output(
        shape,
        options,
        SkinnyOutputParams {
            auto_enabled: true,
            min_rows: MR,
            min_inner: 2 * LANES,
            min_cols: LANES,
            // A pair of right rows fits on one cache line.
            max_cols: caches.line / 2,
            cols_per_group: LANES,
            bytes_per_group: 2 * LANES,
            resident_depth: k.div_ceil(2),
            padded_output: false,
            max_bytes: caches.l2 / 2,
        },
    )
}

pub(super) fn gemm<const P: u64>(
    a: &[Fp<P>],
    right: RightOperand<'_, Fp<P>>,
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P>],
    kernel: PackedTileFn,
) {
    let depth = k.div_ceil(2);
    let groups = n.div_ceil(LANES);
    let tile_groups = groups.min(NR / LANES);
    let panel_len = tile_groups * depth;
    let from_mont = &build_small_prime_tables::<P>().from_mont;
    let (b, stride_t, stride_j) = match right {
        RightOperand::RowMajor(b) => (b, n, 1),
        RightOperand::Transposed(bt) => (bt, 1, k),
    };
    let canon = |t: usize, j: usize| {
        from_mont[usize::from(b[t * stride_t + j * stride_j].raw_storage() as u8)]
    };
    let mut packed = vec![[0u8; 2 * LANES]; groups.checked_mul(depth).expect("right panel size")];
    for (tile, panel) in packed.chunks_mut(panel_len).enumerate() {
        let start = tile * NR;
        let width = NR.min(n - start);
        let tile_groups = width.div_ceil(LANES);
        for (pair, row) in panel.chunks_exact_mut(tile_groups).enumerate() {
            let t = 2 * pair;
            for (j, bytes) in row
                .as_flattened_mut()
                .chunks_exact_mut(2)
                .take(width)
                .enumerate()
            {
                bytes[0] = canon(t, start + j);
                if t + 1 < k {
                    bytes[1] = canon(t + 1, start + j);
                }
            }
        }
    }

    let mut left = vec![[0u32; MR]; depth];
    for i in (0..m).step_by(MR) {
        let live_rows = MR.min(m - i);
        // Replicate the final row in a partial tile. Only live rows are stored.
        let rows: [&[Fp<P>]; MR] = std::array::from_fn(|r| {
            let start = (i + r.min(live_rows - 1)) * k;
            &a[start..start + k]
        });
        let pairs = rows.map(|row| row.as_chunks::<2>().0);
        for (t, dest) in left[..k / 2].iter_mut().enumerate() {
            *dest = pairs.map(|row| {
                let [lo, hi] = row[t];
                lo.raw_storage() as u32 | ((hi.raw_storage() as u32) << 16)
            });
        }
        if k % 2 == 1 {
            left[k / 2] = rows.map(|row| row[k - 1].raw_storage() as u32);
        }

        for (tile, panel) in packed.chunks(panel_len).enumerate() {
            let j = tile * NR;
            let width = NR.min(n - j);
            let result = kernel(&left, panel, width.div_ceil(LANES), P as u8);
            for (r, row) in result[..live_rows].iter().enumerate() {
                let start = (i + r) * n + j;
                super::unpack_small_prime_storage(&mut out[start..start + width], &row[..width]);
            }
        }
    }
}

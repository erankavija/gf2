//! Pair packing for the GF(251) integer panel.

use super::{Fp, RightOperand};
use crate::field::resources::ResourceMarker;
use crate::tuning::{self, SkinnyOutputGemm, SkinnyOutputParams};
use gf2_kernels_simd::fp_small_panel::{SmallPrimePanelFns, LANES, MR, NR};

pub(super) fn fits(k: usize, n: usize) -> bool {
    use std::alloc::Layout;
    let depth = k.div_ceil(2);
    Layout::array::<[[u16; 2]; MR]>(depth).is_ok()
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

pub(super) fn gemm<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    right: RightOperand<'_, Fp<P, M>>,
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    fns: &SmallPrimePanelFns,
) {
    let depth = k.div_ceil(2);
    let groups = n.div_ceil(LANES);
    // Balance vector groups over the minimum number of tiles to limit live sums.
    let tiles = groups.div_ceil(NR / LANES);
    let tile_groups = groups.div_ceil(tiles);
    let tile_cols = tile_groups * LANES;
    let panel_len = tile_groups * depth;
    let from_mont = super::small_prime_tables::<P, M>().map(|t| &*t.from_mont);
    let (b, stride_t, stride_j) = match right {
        RightOperand::RowMajor(b) => (b, n, 1),
        RightOperand::Transposed(bt) => (bt, 1, k),
    };
    let canon = |t: usize, j: usize| {
        let x = b[t * stride_t + j * stride_j];
        match from_mont {
            Some(table) => table[usize::from(x.raw_storage() as u8)],
            None => super::canonical_byte(x),
        }
    };
    let mut packed = vec![[0u8; 2 * LANES]; groups.checked_mul(depth).expect("right panel size")];
    for (tile, panel) in packed.chunks_mut(panel_len).enumerate() {
        let start = tile * tile_cols;
        let width = tile_cols.min(n - start);
        let tile_groups = width.div_ceil(LANES);
        for (pair, row) in panel.chunks_exact_mut(tile_groups).enumerate() {
            let t = 2 * pair;
            for (j, bytes) in row
                .as_flattened_mut()
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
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

    // Rows past a partial final tile keep stale pairs; their outputs are dropped.
    let mut left = vec![[0u16; 2]; MR * depth];
    for i in (0..m).step_by(MR) {
        let live_rows = MR.min(m - i);
        for (r, dst) in left.chunks_exact_mut(depth).take(live_rows).enumerate() {
            let row = &a[(i + r) * k..][..k];
            fns.pack_pairs(row, |x| x.raw_storage() as u16, dst);
        }

        for (tile, panel) in packed.chunks(panel_len).enumerate() {
            let j = tile * tile_cols;
            let width = tile_cols.min(n - j);
            let result = (fns.packed_tile_fn)(&left, panel, width.div_ceil(LANES), P as u8);
            for (r, row) in result[..live_rows].iter().enumerate() {
                let start = (i + r) * n + j;
                super::unpack_small_prime_storage(&mut out[start..start + width], &row[..width]);
            }
        }
    }
}

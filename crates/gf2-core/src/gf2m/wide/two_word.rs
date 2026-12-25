//! Two-limb classical GEMM and CSR products. Reduction modulo the field
//! polynomial is linear over GF(2), so each output needs just one reduction
//! after the complete dot.

use super::{clmul_wide_dispatch, Gf2mWide, Gf2mWideConfig, ProductWrite};

type Pair = [u64; 2];
type Dot = fn(&[Pair], &[Pair]) -> [u64; 4];

fn portable(a: &[Pair], b: &[Pair]) -> [u64; 4] {
    let mut product = [0; 4];
    for (x, y) in a.iter().zip(b) {
        clmul_wide_dispatch(x, y, &mut product, ProductWrite::Accumulate, true);
    }
    product
}

fn kernel() -> Dot {
    #[cfg(feature = "simd")]
    if let Some(fns) = crate::simd::maybe_gf2m_wide() {
        return fns.dot128_fn;
    }
    portable
}

impl<const N: usize, C: Gf2mWideConfig<N>, R: crate::field::resources::ResourceMarker>
    Gf2mWide<N, C, R>
{
    pub(super) fn two_word_gemm(
        a: &[Self],
        bt: &[Self],
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) {
        debug_assert_eq!(N, 2);
        if out.is_empty() || k == 0 {
            out.fill(Self::zero());
            return;
        }
        let dot = kernel();
        let mut local = <[Vec<u64>; 3]>::default();
        #[cfg(not(verify_lean))]
        let buffers = scratch.map(|part| &mut part.get::<super::WordGemmWorkspace>().buffers);
        #[cfg(verify_lean)]
        let buffers = scratch.and_then(|_| None);
        let [left, right, _] = buffers.unwrap_or(&mut local);
        for (buf, input) in [(&mut *left, a), (&mut *right, bt)] {
            buf.clear();
            buf.reserve(2 * input.len());
            buf.extend(input.iter().flat_map(|x| [x.words[0], x.words[1]]));
        }
        let left = left.as_chunks::<2>().0;
        let right = right.as_chunks::<2>().0;
        let reducer = &Self::REDUCER;
        let row = |(i, dst): (usize, &mut [Self])| {
            let x = &left[i * k..(i + 1) * k];
            for (cell, y) in dst.iter_mut().zip(right.chunks_exact(k)) {
                *cell = Self::from_words_unchecked(reducer.reduce_slice_routed(&dot(x, y), false));
            }
        };
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        {
            use rayon::prelude::*;
            // Give each worker at least one L1-sized sweep of products.
            let rows = (crate::compute::HostCaches::detect().l1d / size_of::<Pair>())
                .div_ceil(right.len())
                .max(1);
            if out.len() / n / 2 >= rows
                && !crate::field::panel_gemm::in_parallel_base_batch()
                && rayon::current_num_threads() > 1
            {
                out.par_chunks_mut(n)
                    .with_min_len(rows)
                    .enumerate()
                    .for_each(row);
                return;
            }
        }
        out.chunks_mut(n).enumerate().for_each(row);
    }

    /// Writes `out = A · rhs` for the CSR matrix `A` and the row-major `rhs` of
    /// `width` columns, gathering each output's operand pairs for one dot. An
    /// empty row writes zeros without arithmetic.
    pub(super) fn two_word_csr(
        row_ptr: &[usize],
        cols: &[usize],
        values: &[Self],
        rhs: &[Self],
        width: usize,
        out: &mut [Self],
    ) {
        debug_assert_eq!(N, 2);
        let dot = kernel();
        let reducer = &Self::REDUCER;
        let pair = |x: &Self| [x.words[0], x.words[1]];
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for (bounds, dst) in row_ptr.windows(2).zip(out.chunks_exact_mut(width)) {
            let range = bounds[0]..bounds[1];
            if range.is_empty() {
                dst.fill(Self::zero());
                continue;
            }
            left.clear();
            left.extend(values[range.clone()].iter().map(pair));
            for (j, cell) in dst.iter_mut().enumerate() {
                right.clear();
                right.extend(
                    cols[range.clone()]
                        .iter()
                        .map(|&c| pair(&rhs[c * width + j])),
                );
                *cell = Self::from_words_unchecked(
                    reducer.reduce_slice_routed(&dot(&left, &right), false),
                );
            }
        }
    }
}

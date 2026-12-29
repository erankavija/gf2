//! A one-sided block Krylov basis and its monic matrix generator.

use super::{
    offer_window, seeded_projection_vector, BerlekampMassey, EarlyStop, FieldMatrix, FieldPoly,
    FiniteField, WIEDEMANN_DEFAULT_SEED,
};
use crate::field::vec::clone_slice;
use crate::field::PresentationCoordinates;
use crate::gfp::simd_ops::MediumBlockProduct;

/// Balance the n³/k entries packed by the block products against the
/// 2kn² entries read by the companion projections. Fit both forms of the
/// RHS and the active matrix rows in the per-core cache budget.
pub(super) fn width(n: usize, requested: usize) -> usize {
    let caches = crate::tuning::host_caches();
    width_for_cache(
        n,
        requested,
        caches.l2,
        caches.last_level_per_core().max(caches.l2),
    )
}

fn width_for_cache(n: usize, requested: usize, l2: usize, cache: usize) -> usize {
    if n < 2 || requested == 1 {
        return 1;
    }
    let (rows, cols) = gf2_kernels_simd::fp_medium_f64::ExactTile::FourByTwelve.shape();
    let cache_cols = (cache / size_of::<f64>() / n).saturating_sub(rows) / 2;
    if requested != 0 && requested < n && requested <= cache_cols {
        return requested;
    }
    if n.saturating_mul(n).saturating_mul(size_of::<u16>()) <= l2 {
        return 1;
    }
    let limit = cache_cols.min((n / 2).isqrt());
    if limit >= cols {
        limit / cols * cols
    } else {
        limit
    }
}

#[test]
fn configured_width_overrides_automatic_tile_count() {
    let (rows, cols) = gf2_kernels_simd::fp_medium_f64::ExactTile::FourByTwelve.shape();
    let n = 2 * cols * cols;
    let cache = size_of::<f64>() * n * (rows + 4 * cols);
    for (selector, expected) in [
        (0, cols),
        (1, 1),
        (2, 2),
        (cols * 2, cols * 2),
        (cols * 2 + 1, cols),
        (n, cols),
    ] {
        assert_eq!(width_for_cache(n, selector, cache, cache), expected);
    }
    assert_eq!(width_for_cache(n, 1, 0, 0), 1);
}

pub(super) fn full_degree<F: FiniteField>(
    choice: crate::reference::Routes,
    a: &FieldMatrix<F>,
    k: usize,
) -> Option<FieldPoly<F>> {
    let n = a.rows();
    if k < 2 || k > n {
        return None;
    }
    #[cfg(test)]
    crate::field::matrix::record_gemm_observation(|o| o.krylov_width = Some(k));
    let zero = a.get(0, 0).zero_like();
    let coords = zero.presentation_coordinates()?;
    let mut product = MediumBlockProduct::pack(a.as_data_slice(), n, k, &coords)?;
    let mut seed = WIEDEMANN_DEFAULT_SEED;
    let mut block = vec![0u16; n * k];
    for c in 0..k {
        let v = seeded_projection_vector(&mut seed, n, &zero);
        for (row, x) in block.chunks_exact_mut(k).zip(v.as_slice()) {
            row[c] = coords.encode_u16_unchecked(x)?;
        }
    }

    let projection = block.chunks_exact(k).position(|row| row[0] != 0)?;
    let delta = offer_window::<F>(choice, n);
    let mut bm = BerlekampMassey::new(zero.clone());

    // K = [V, AV, ...], truncated at n columns. Its final k columns
    // are the chain ends, including when the chain lengths differ by one.
    let mut basis = FieldMatrix::new(n, n, zero.clone());
    let mut ends = FieldMatrix::new(n, k, zero.clone());
    let mut next = vec![0; n * k];
    for first in (0..n).step_by(k) {
        let count = k.min(n - first);
        let mut term = zero.clone();
        coords.decode(&mut term, &[u64::from(block[projection * k])]);
        bm.push(term);
        if bm.early_offer(n, delta, EarlyStop::Abandon) {
            return None;
        }
        product.apply(&block, &mut next);
        for r in 0..n {
            for c in 0..count {
                coords.decode(
                    &mut basis.row_mut(r)[first + c],
                    &[u64::from(block[r * k + c])],
                );
                if first + c >= n - k {
                    coords.decode(
                        &mut ends.row_mut(r)[first + c - (n - k)],
                        &[u64::from(next[r * k + c])],
                    );
                }
            }
        }
        std::mem::swap(&mut block, &mut next);
    }
    drop(product);

    // K C = A K[:, n-k..]. Each column expresses a chain's first
    // omitted power in the retained monomials A^(j/k) V[:, j%k].
    // These are the minimal matrix generator's columns: a relation
    // among the retained monomials would contradict independence of K.
    let feedback = basis
        .solve_batch_dispatch(choice, &ends)?
        .transpose_reusing(choice, None);
    let packed = F::try_prepack_matvec(feedback.as_data_slice(), k, n)?;
    let mut history = clone_slice(basis.row(projection), 0);
    let mut tail = vec![zero.clone(); k];
    for t in bm.len()..2 * n {
        // One row of K contains the first n interleaved moments. Each
        // right multiplication by the companion shifts that window by k.
        packed.matvec(&history[history.len() - n..], &mut tail);
        history.extend_from_slice(&tail);
        bm.push(history[t * k].clone());
    }
    // This scalar sequence belongs to an operator similar to A. Its
    // generator divides minpoly(A), so degree n certifies charpoly(A).
    (bm.linear_complexity() == n).then(|| bm.annihilator())
}

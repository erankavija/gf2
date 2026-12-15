//! Polynomial-basis GF(2^8) square products over binary matrix planes.

use super::byte_table::{GemmShape, Gf256GemmBlocking};
use crate::kernels::ops;
use crate::BitMatrix;

#[derive(Debug, PartialEq, Eq)]
enum Schedule {
    Serial,
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    Parallel,
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
fn enough_parallel_work(n: usize, depth: usize, workers: usize) -> bool {
    const LEAVES: usize = 3usize.pow(u8::BITS.ilog2());
    // To amortize the serial split and join, budget one inner block per
    // worker. Double it when the table stride can cause split vector loads.
    let words = n / 64;
    let spans = 1 + usize::from(!words.is_multiple_of(ops::resolve_vector_words(words)));
    workers <= LEAVES && n / workers / spans >= depth
}

// One byte block spans half the L2 at the chosen depth and ends at a
// kernel strip. Slicing amortizes conversion once a row spans several blocks.
#[inline]
fn schedule(shape: &GemmShape, blocking: Gf256GemmBlocking) -> Option<Schedule> {
    let GemmShape { m, k, n } = *shape;
    if m != n || k != n || n == 0 || !n.is_multiple_of(64) {
        return None;
    }
    let minimum = crate::tuning::active().gemm().gf256_karatsuba_min_order();
    if minimum.map_or(n <= blocking.width(), |order| n < order.get()) {
        return None;
    }
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    {
        if crate::field::panel_gemm::in_parallel_base_batch() {
            return None;
        }
        let workers = rayon::current_num_threads();
        if workers > 1 {
            return (minimum.is_some() || enough_parallel_work(n, blocking.depth(), workers))
                .then_some(Schedule::Parallel);
        }
    }
    Some(Schedule::Serial)
}

pub(super) fn try_multiply(
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b: &[u8],
    modulus: u8,
    out: &mut [u8],
) -> bool {
    match schedule(shape, blocking) {
        None => return false,
        Some(Schedule::Serial) => {
            product::<false>(a, b, shape.n, modulus, out, |x, y| x * y, || {})
        }
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        Some(Schedule::Parallel) => crate::field::matrix::exclude_pool_waits(|| {
            product::<true>(a, b, shape.n, modulus, out, |x, y| x * y, || {});
        }),
    }
    #[cfg(any(test, feature = "test-support"))]
    super::byte_table::LAST_GF256_GEMM_ROUTE.set(Some(super::Gf256GemmRoute::Karatsuba));
    true
}

fn split(a: &[u8], n: usize) -> [BitMatrix; 8] {
    let mut planes = std::array::from_fn(|_| BitMatrix::zeros(n, n));
    for (r, row) in a.chunks_exact(n).enumerate() {
        for (j, chunk) in row.as_chunks::<64>().0.iter().enumerate() {
            let mut words = [0u64; 8];
            for (byte, octet) in chunk.as_chunks::<8>().0.iter().enumerate() {
                let v = u64::from_le_bytes(*octet);
                for (p, word) in words.iter_mut().enumerate() {
                    // Gather bit p of each byte in column order into the high byte.
                    let bits = ((v >> p) & 0x0101_0101_0101_0101)
                        .wrapping_mul(0x0102_0408_1020_4080)
                        >> 56;
                    *word |= bits << (8 * byte);
                }
            }
            for (plane, w) in planes.iter_mut().zip(words) {
                plane.row_words_mut(r)[j] = w;
            }
        }
    }
    planes
}

// Entry v places bit j of v in the low bit of byte j.
const SPREAD: [u64; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut j = 0;
        while j < 8 {
            t[i] |= (((i >> j) & 1) as u64) << (8 * j);
            j += 1;
        }
        i += 1;
    }
    t
};

fn join(planes: &[BitMatrix], n: usize, out: &mut [u8]) {
    for (r, row) in out.chunks_exact_mut(n).enumerate() {
        for (j, chunk) in row.as_chunks_mut::<64>().0.iter_mut().enumerate() {
            let bits: [[u8; 8]; 8] =
                std::array::from_fn(|q| planes[q].row_words(r)[j].to_le_bytes());
            for (k, octet) in chunk.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let mut v = 0u64;
                for (q, plane) in bits.iter().enumerate() {
                    v |= SPREAD[usize::from(plane[k])] << q;
                }
                *octet = v.to_le_bytes();
            }
        }
    }
}

fn xor_into(dst: &mut BitMatrix, src: &BitMatrix) {
    let xor = ops::resolve_xor_inplace(dst.stride_words());
    for r in 0..dst.rows() {
        xor(dst.row_words_mut(r), src.row_words(r));
    }
}

fn karatsuba<const PARALLEL: bool>(
    a: &[BitMatrix],
    b: &[BitMatrix],
    leaf: &(impl Fn(&BitMatrix, &BitMatrix) -> BitMatrix + Sync),
) -> Vec<BitMatrix> {
    if a.len() == 1 {
        return vec![leaf(&a[0], &b[0])];
    }
    let h = a.len() / 2;
    let sum = |x: &[BitMatrix]| {
        let mut s = x[..h].to_vec();
        for (dst, src) in s.iter_mut().zip(&x[h..]) {
            xor_into(dst, src);
        }
        s
    };
    let lo = || karatsuba::<PARALLEL>(&a[..h], &b[..h], leaf);
    let hi = || karatsuba::<PARALLEL>(&a[h..], &b[h..], leaf);
    let mid = || karatsuba::<PARALLEL>(&sum(a), &sum(b), leaf);
    #[cfg(feature = "parallel")]
    let products = if PARALLEL {
        rayon::join(|| rayon::join(lo, hi), mid)
    } else {
        ((lo(), hi()), mid())
    };
    #[cfg(not(feature = "parallel"))]
    let products = ((lo(), hi()), mid());
    let ((mut low, mut high), mut cross) = products;

    // Recover A0 B1 + A1 B0 before updating either source. Shifted by h,
    // the middle coefficient fills the gap between low and x^(2h) high.
    let xor = ops::resolve_xor_sources(a[0].stride_words());
    for (i, dst) in cross.iter_mut().enumerate() {
        for r in 0..dst.rows() {
            xor(
                dst.row_words_mut(r),
                &[low[i].row_words(r), high[i].row_words(r)],
            );
        }
    }
    for (dst, src) in low[h..].iter_mut().zip(&cross) {
        xor_into(dst, src);
    }
    for (dst, src) in high.iter_mut().zip(&cross[h..]) {
        xor_into(dst, src);
    }
    low.push(cross.swap_remove(h - 1));
    low.extend(high);
    low
}

/// Multiplies two row-major GF(2^8) squares through 27 binary products.
/// `modulus` omits the leading bit. `phase_done` runs after splitting,
/// multiplication, reduction and joining. With `parallel` enabled, setting
/// `PARALLEL` schedules independent subproducts on the current Rayon pool.
/// Plane storage is quadratic in the order.
///
/// # Panics
///
/// Panics unless the buffers are squares of positive order `n` divisible
/// by 64. The binary product must return a square of the same order.
#[doc(hidden)]
pub fn product<const PARALLEL: bool>(
    a: &[u8],
    b: &[u8],
    n: usize,
    modulus: u8,
    out: &mut [u8],
    leaf: impl Fn(&BitMatrix, &BitMatrix) -> BitMatrix + Sync,
    mut phase_done: impl FnMut(),
) {
    assert!(n > 0 && n.is_multiple_of(64));
    assert!(n.checked_mul(n) == Some(a.len()) && b.len() == a.len() && out.len() == a.len());
    let mut c = {
        let (a, b) = (split(a, n), split(b, n));
        phase_done();
        karatsuba::<PARALLEL>(&a, &b, &leaf)
    };
    phase_done();
    // Descend so each folded high coefficient contributes to later folds.
    while c.len() > 8 {
        let top = c.pop().unwrap();
        let shift = c.len() - 8;
        for (i, dst) in c[shift..].iter_mut().enumerate() {
            if modulus & (1 << i) != 0 {
                xor_into(dst, &top);
            }
        }
    }
    phase_done();
    join(&c, n, out);
    phase_done();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_route_starts_after_one_byte_block_in_one_worker() {
        let blocking = Gf256GemmBlocking::structural();
        let boundary = blocking.width() / 64 * 64;
        let square = |n| schedule(&GemmShape { m: n, k: n, n }, blocking);
        let check = || {
            assert_eq!(square(boundary), None);
            assert_eq!(square(boundary + 1), None);
            assert_eq!(square(boundary + 64), Some(Schedule::Serial));
            #[cfg(all(feature = "parallel", not(verify_lean)))]
            crate::field::panel_gemm::with_base_batch(false, || {
                assert_eq!(square(boundary + 64), None);
            });
        };
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        crate::compute::field::run_in_dedicated_parallel_pool(1, check);
        #[cfg(any(not(feature = "parallel"), verify_lean))]
        check();
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn parallel_route_requires_work_per_worker_and_skips_base_batches() {
        use std::num::NonZeroUsize;

        let shape = GemmShape {
            m: 128,
            k: 128,
            n: 128,
        };
        let square = |depth, width| {
            let blocking = Gf256GemmBlocking::new(
                NonZeroUsize::new(depth).unwrap(),
                NonZeroUsize::new(width).unwrap(),
                NonZeroUsize::MIN,
            );
            schedule(&shape, blocking)
        };
        for workers in [2, 3, 5, 6] {
            crate::compute::field::run_in_dedicated_parallel_pool(workers, || {
                assert_eq!(square(1, shape.n), None);
                assert_eq!(square(shape.k, 64), None);
                assert_eq!(square(1, 64), Some(Schedule::Parallel));
                for multi_wave in [false, true] {
                    crate::field::panel_gemm::with_base_batch(multi_wave, || {
                        assert_eq!(square(1, 64), None);
                    });
                }
                assert_eq!(square(1, 64), Some(Schedule::Parallel));
            });
        }
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn parallel_budget_accounts_for_table_alignment_and_available_leaves() {
        let vector = ops::resolve_vector_words(usize::MAX);
        let aligned = 64 * vector;
        assert!(enough_parallel_work(aligned, aligned / 2, 2));
        assert!(!enough_parallel_work(aligned, aligned / 2 + 1, 2));
        if vector > 1 {
            let partial = aligned + 64;
            assert!(enough_parallel_work(partial, partial / 4, 2));
            assert!(!enough_parallel_work(partial, partial / 4 + 1, 2));
        }
        assert!(enough_parallel_work(aligned, 1, 27));
        assert!(!enough_parallel_work(aligned, 1, 28));
    }
}

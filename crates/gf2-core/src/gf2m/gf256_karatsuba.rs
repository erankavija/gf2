//! Polynomial-basis GF(2^8) square products over binary matrix planes.

use super::byte_table::{GemmShape, Gf256GemmBlocking};
use super::sliced::{explicit_minimum, karatsuba, reduce};
use crate::alg::m4rm::multiply_serial;
#[cfg(all(feature = "parallel", not(verify_lean)))]
use crate::kernels::ops;
use crate::reference::{Choices, Routes};
use crate::BitMatrix;

#[derive(Debug, PartialEq, Eq)]
enum Schedule {
    Serial,
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    Parallel,
}

#[cfg(all(feature = "parallel", not(verify_lean)))]
fn enough_parallel_work(routes: Routes, n: usize, depth: usize, workers: usize) -> bool {
    const LEAVES: usize = 3usize.pow(u8::BITS.ilog2());
    // To amortize the serial split and join, budget one inner block per
    // worker. Double it when the table stride can cause split vector loads.
    let words = n / 64;
    let spans = 1 + usize::from(!words.is_multiple_of(ops::bind_vector_words(routes, words)));
    workers <= LEAVES && n / workers / spans >= depth
}

// One byte block spans half the L2 at the chosen depth and ends at a
// kernel strip. Slicing amortizes conversion once a row spans several blocks.
#[inline]
fn schedule(routes: Routes, shape: &GemmShape, blocking: Gf256GemmBlocking) -> Option<Schedule> {
    let GemmShape { m, k, n } = *shape;
    if m != n || k != n || n == 0 || !n.is_multiple_of(64) {
        return None;
    }
    let minimum = explicit_minimum(routes);
    if minimum.map_or(n <= blocking.width(), |order| n < order) {
        return None;
    }
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    {
        if crate::field::panel_gemm::in_parallel_base_batch() {
            return None;
        }
        let workers = rayon::current_num_threads();
        if workers > 1 {
            return (minimum.is_some()
                || enough_parallel_work(routes, n, blocking.depth(), workers))
            .then_some(Schedule::Parallel);
        }
    }
    Some(Schedule::Serial)
}

/// Whether [`try_multiply`] takes the bit-sliced product at `shape`.
pub(super) fn takes_bit_sliced_route(
    routes: Routes,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
) -> bool {
    schedule(routes, shape, blocking).is_some()
}

pub(super) fn try_multiply(
    routes: Routes,
    shape: &GemmShape,
    blocking: Gf256GemmBlocking,
    a: &[u8],
    b: &[u8],
    modulus: u8,
    out: &mut [u8],
) -> bool {
    let leaf = |a: &_, b: &_| multiply_serial(routes, a, b);
    match schedule(routes, shape, blocking) {
        None => return false,
        Some(Schedule::Serial) => {
            product_dispatch::<false>(routes, [a, b], shape.n, modulus, out, leaf, || {})
        }
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        Some(Schedule::Parallel) => crate::field::matrix::exclude_pool_waits(|| {
            product_dispatch::<true>(routes, [a, b], shape.n, modulus, out, leaf, || {});
        }),
    }
    #[cfg(any(test, feature = "test-support"))]
    super::byte_table::LAST_GF256_GEMM_ROUTE.set(Some(super::Gf256GemmRoute::Karatsuba));
    true
}

// Byte-lane gathers and spreads avoid the generic slicer's transposes for 8-bit planes.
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
#[cfg(any(test, feature = "test-support"))]
pub fn product<const PARALLEL: bool>(
    a: &[u8],
    b: &[u8],
    n: usize,
    modulus: u8,
    out: &mut [u8],
    leaf: impl Fn(&BitMatrix, &BitMatrix) -> BitMatrix + Sync,
    phase_done: impl FnMut(),
) {
    product_dispatch::<PARALLEL>(
        crate::reference::Ordinary,
        [a, b],
        n,
        modulus,
        out,
        leaf,
        phase_done,
    );
}

pub(crate) fn product_dispatch<const PARALLEL: bool>(
    choice: impl Choices,
    [a, b]: [&[u8]; 2],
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
        karatsuba::<PARALLEL>(choice, &a, &b, &leaf)
    };
    phase_done();
    reduce(choice, &mut c, 8, u64::from(modulus));
    phase_done();
    join(&c, n, out);
    phase_done();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    #[test]
    fn structural_route_starts_after_one_byte_block_in_one_worker() {
        let blocking = Gf256GemmBlocking::structural();
        let boundary = blocking.width() / 64 * 64;
        let square = |n| schedule(Routes::AUTOMATIC, &GemmShape { m: n, k: n, n }, blocking);
        let check = || {
            assert_eq!(square(boundary), None);
            assert_eq!(square(boundary + 1), None);
            assert_eq!(square(boundary + 64), Some(Schedule::Serial));
            #[cfg(all(feature = "parallel", not(verify_lean)))]
            crate::field::panel_gemm::with_base_batch(false, 1, || {
                assert_eq!(square(boundary + 64), None);
            });
        };
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(1), check);
        #[cfg(any(not(feature = "parallel"), verify_lean))]
        check();
    }

    #[test]
    fn byte_capability_reports_the_bit_sliced_route() {
        use crate::field::FiniteField;
        type Byte = crate::gf2m::Gf256<crate::gf2m::Poly11d>;
        let blocking = Gf256GemmBlocking::structural();
        let width = blocking.width() / 64 * 64;
        let shapes = [
            (width, width, width),
            (width + 64, width + 64, width + 64),
            (2 * width, 2 * width, 2 * width),
            (2 * width, 2 * width, 2 * width - 8),
            (2 * width - 1, 2 * width - 1, 2 * width - 1),
            (0, 0, 0),
        ];
        let scalar = crate::gf2m::wide_config::scalar_dispatch::<1, crate::gf2m::Poly11d>();
        let check = || {
            for (m, k, n) in shapes {
                let shape = GemmShape { m, k, n };
                let expected = !scalar && schedule(Routes::AUTOMATIC, &shape, blocking).is_some();
                assert_eq!(
                    Byte::gemm_capability(Routes::AUTOMATIC, m, k, n).subcubic,
                    expected,
                    "{m}x{k}x{n}"
                );
                assert_eq!(
                    Byte::zero()
                        .gemm_capability_for(Routes::AUTOMATIC, m, k, n)
                        .subcubic,
                    expected,
                    "{m}x{k}x{n}"
                );
            }
            #[cfg(all(feature = "parallel", not(verify_lean)))]
            crate::field::panel_gemm::with_base_batch(false, rayon::current_num_threads(), || {
                assert!(
                    !Byte::gemm_capability(Routes::AUTOMATIC, 2 * width, 2 * width, 2 * width)
                        .subcubic
                );
            });
        };
        #[cfg(all(feature = "parallel", not(verify_lean)))]
        for workers in [1, 4] {
            crate::compute::field::run_in_dedicated_parallel_pool(
                NonZeroUsize::new(workers),
                check,
            );
        }
        #[cfg(any(not(feature = "parallel"), verify_lean))]
        check();
        #[cfg(feature = "simd")]
        if !scalar {
            let n = 2 * width;
            let serial = || assert!(Byte::gemm_capability(Routes::AUTOMATIC, n, n, n).subcubic);
            #[cfg(all(feature = "parallel", not(verify_lean)))]
            crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(1), serial);
            #[cfg(any(not(feature = "parallel"), verify_lean))]
            serial();
        }
    }

    #[test]
    fn other_carriers_report_no_subcubic_product() {
        use crate::field::FiniteField;
        let n = 2 * Gf256GemmBlocking::structural().width() / 64 * 64;
        assert!(!crate::gfp::Fp::<7>::gemm_capability(Routes::AUTOMATIC, n, n, n).subcubic);
        assert!(
            !crate::gfp::Fp::<2_147_483_647>::gemm_capability(Routes::AUTOMATIC, n, n, n).subcubic
        );
        assert!(
            !crate::gf2m::Gf2mWide::<1, crate::gf2m::Poly11b>::gemm_capability(
                Routes::AUTOMATIC,
                n,
                n,
                n
            )
            .subcubic
        );
        let runtime = crate::gf2m::Gf2mField::gf256().element(0u64);
        assert!(
            !runtime
                .gemm_capability_for(Routes::AUTOMATIC, n, n, n)
                .subcubic
        );
        struct Fp7Quadratic;
        impl crate::gfpn::ExtConfig for Fp7Quadratic {
            type BaseField = crate::gfp::Fp<7>;
            const NON_RESIDUE: crate::gfp::Fp<7> = crate::gfp::Fp::<7>::new(6);
        }
        assert!(
            !crate::gfpn::QuadraticExt::<Fp7Quadratic>::gemm_capability(Routes::AUTOMATIC, n, n, n)
                .subcubic
        );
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
            schedule(Routes::AUTOMATIC, &shape, blocking)
        };
        for workers in [2, 3, 5, 6] {
            crate::compute::field::run_in_dedicated_parallel_pool(
                NonZeroUsize::new(workers),
                || {
                    // A partial stride doubles the budget only for a
                    // backend that actually loads more than one word.
                    if workers == 2 {
                        use crate::reference::BitBackend;
                        let words = ops::bind_vector_words(Routes::AUTOMATIC, usize::MAX) + 1;
                        let n = 64 * words;
                        let partial = GemmShape { m: n, k: n, n };
                        let blocking = Gf256GemmBlocking::new(
                            NonZeroUsize::new(n / workers).unwrap(),
                            NonZeroUsize::new(64).unwrap(),
                            NonZeroUsize::MIN,
                        );
                        for backend in [
                            BitBackend::Automatic,
                            BitBackend::Scalar,
                            BitBackend::SimdFrom(words),
                            BitBackend::SimdFrom(words + 1),
                        ] {
                            let routes = Routes::AUTOMATIC.with_bit_backend(backend);
                            let width = ops::bind_vector_words(routes, words);
                            let expected =
                                words.is_multiple_of(width).then_some(Schedule::Parallel);
                            assert_eq!(
                                schedule(routes, &partial, blocking),
                                expected,
                                "{backend:?}"
                            );
                        }
                    }
                    assert_eq!(square(1, shape.n), None);
                    assert_eq!(square(shape.k, 64), None);
                    assert_eq!(square(1, 64), Some(Schedule::Parallel));
                    for multi_wave in [false, true] {
                        crate::field::panel_gemm::with_base_batch(multi_wave, workers, || {
                            assert_eq!(square(1, 64), None);
                        });
                    }
                    assert_eq!(square(1, 64), Some(Schedule::Parallel));
                },
            );
        }
    }

    /// The operator control shows that a binary leaf of this order splits into
    /// row strips on the same pool when it may.
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn leaves_run_serially_under_the_parallel_schedule() {
        use crate::alg::m4rm::tests::count_strips;
        use std::num::NonZeroUsize;

        let n = 2048;
        let shape = GemmShape { m: n, k: n, n };
        let blocking = Gf256GemmBlocking::new(
            NonZeroUsize::MIN,
            NonZeroUsize::new(64).unwrap(),
            NonZeroUsize::MIN,
        );
        let plane = BitMatrix::random_seeded(n, n, 1);
        let a: Vec<u8> = (0..n * n).map(|i| (i * 167 + i / n) as u8).collect();
        let mut out = vec![0; n * n];
        assert!(count_strips(2, || drop(&plane * &plane)) > 1);
        let strips = count_strips(2, || {
            assert_eq!(
                schedule(Routes::AUTOMATIC, &shape, blocking),
                Some(Schedule::Parallel)
            );
            assert!(try_multiply(
                Routes::AUTOMATIC,
                &shape,
                blocking,
                &a,
                &a,
                crate::gf2m::POLY_11D as u8,
                &mut out
            ));
        });
        assert_eq!(strips, 0);
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn parallel_budget_accounts_for_table_alignment_and_available_leaves() {
        let vector = ops::bind_vector_words(crate::reference::Ordinary, usize::MAX);
        let aligned = 64 * vector;
        assert!(enough_parallel_work(
            Routes::AUTOMATIC,
            aligned,
            aligned / 2,
            2
        ));
        assert!(!enough_parallel_work(
            Routes::AUTOMATIC,
            aligned,
            aligned / 2 + 1,
            2
        ));
        if vector > 1 {
            let partial = aligned + 64;
            assert!(enough_parallel_work(
                Routes::AUTOMATIC,
                partial,
                partial / 4,
                2
            ));
            assert!(!enough_parallel_work(
                Routes::AUTOMATIC,
                partial,
                partial / 4 + 1,
                2
            ));
        }
        assert!(enough_parallel_work(Routes::AUTOMATIC, aligned, 1, 27));
        assert!(!enough_parallel_work(Routes::AUTOMATIC, aligned, 1, 28));
    }
}

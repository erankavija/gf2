//! Rayon execution of [`crate::gfpn::BatchExtField`] products: a
//! Structure-of-Arrays batch is split into chunks and each rayon task runs
//! the kernels of the single-thread path on one chunk.

#[cfg(feature = "parallel")]
use crate::field::matrix::{exclude_pool_waits, isolate_observations, map_pool_tasks};
use crate::field::ConstField;
use crate::gfpn::{BatchExtField, ExtConfig, SimdKaratsubaHook};
use crate::tuning;
#[cfg(feature = "parallel")]
use std::num::NonZeroUsize;

pub use super::SOA_PARALLEL_CHUNK_LEN;

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Chunk length the calling thread's last parallel batch product received.
    /// `None` means no product ran since [`reset_last_effective_soa_chunk`].
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_EFFECTIVE_SOA_CHUNK: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Number of output chunks executed by the calling thread's last parallel
    /// batch product.
    pub(crate) static LAST_EFFECTIVE_SOA_PARTITIONS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Returns the chunk length the calling thread's most recent parallel batch
/// product received, or `None` if none ran since
/// [`reset_last_effective_soa_chunk`].
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_effective_soa_chunk() -> Option<usize> {
    LAST_EFFECTIVE_SOA_CHUNK.with(std::cell::Cell::get)
}

/// Returns the output partition count of the most recent parallel batch
/// product, or `None` if none ran since [`reset_last_effective_soa_chunk`].
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_effective_soa_partition_count() -> Option<usize> {
    LAST_EFFECTIVE_SOA_PARTITIONS.with(std::cell::Cell::get)
}

/// Runs `f` inside a dedicated rayon pool of `threads` workers, so that
/// `rayon::current_num_threads` inside `f` reports `threads`; `None` takes
/// rayon's default worker count.
///
/// # Panics
///
/// Panics if the pool cannot be built.
#[cfg(feature = "parallel")]
pub fn run_in_dedicated_parallel_pool<R: Send>(
    threads: Option<NonZeroUsize>,
    f: impl FnOnce() -> R + Send,
) -> R {
    let pool = rayon::ThreadPoolBuilder::new()
        // rayon reads 0 as its default.
        .num_threads(threads.map_or(0, NonZeroUsize::get))
        .build()
        .expect("dedicated pool builds");
    // `f` runs on a pool worker; its records come back to the caller.
    let (result, merge) = exclude_pool_waits(|| pool.install(|| isolate_observations(f)));
    merge();
    result
}

/// Clears the value [`last_effective_soa_chunk`] reports.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_last_effective_soa_chunk() {
    LAST_EFFECTIVE_SOA_CHUNK.with(|cell| cell.set(None));
    LAST_EFFECTIVE_SOA_PARTITIONS.with(|cell| cell.set(None));
}

/// Arm that [`soa_parallel_route`] selects for a batch length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoaParallelRoute {
    /// Run the batch on the calling thread.
    Sequential,
    /// Fan the batch out across the rayon pool.
    Parallel,
}

/// Reports eligibility from the active `soa_batch.parallel_chunk_len()` value.
/// A batch is eligible when it contains at least two full chunks. Eligible work
/// still runs on the calling thread when the rayon pool has one worker.
#[must_use]
pub fn soa_parallel_route(len: usize) -> SoaParallelRoute {
    soa_parallel_route_resolved(tuning::active().soa_batch().parallel_chunk_len(), len)
}

fn soa_parallel_route_resolved(chunk_len: usize, len: usize) -> SoaParallelRoute {
    debug_assert_ne!(chunk_len, 0);
    if len / chunk_len >= 2 {
        SoaParallelRoute::Parallel
    } else {
        SoaParallelRoute::Sequential
    }
}

/// Returns whether a SoA batch of `len` elements is eligible and the rayon
/// pool has more than one worker.
#[cfg(feature = "parallel")]
#[inline]
pub(crate) fn should_parallelize_soa_batch_resolved(chunk_len: usize, len: usize) -> bool {
    soa_parallel_route_resolved(chunk_len, len) == SoaParallelRoute::Parallel
        && rayon::current_num_threads() > 1
}

/// [`BatchExtField::batch_mul_quadratic`] with `chunk_len` elements per rayon
/// task.
#[cfg(feature = "parallel")]
pub(crate) fn batch_mul_quadratic_parallel<F, C>(
    lhs: &BatchExtField<F, 2>,
    rhs: &BatchExtField<F, 2>,
    chunk_len: usize,
) -> BatchExtField<F, 2>
where
    F: ConstField + SimdKaratsubaHook + Send + Sync,
    C: ExtConfig<BaseField = F>,
{
    assert_eq!(
        lhs.len(),
        rhs.len(),
        "batch_mul_quadratic_parallel: length mismatch ({} vs {})",
        lhs.len(),
        rhs.len()
    );

    let len = lhs.len();
    let mut c0 = vec![F::zero(); len];
    let mut c1 = vec![F::zero(); len];

    use rayon::prelude::*;
    let chunks = c0
        .par_chunks_mut(chunk_len)
        .zip(c1.par_chunks_mut(chunk_len))
        .enumerate();
    let _partitions = map_pool_tasks(chunks, |(chunk_idx, (out_c0, out_c1))| {
        let start = chunk_idx * chunk_len;
        let end = start + out_c0.len();
        quadratic_chunk::<F, C>(
            &lhs.coeff(0)[start..end],
            &lhs.coeff(1)[start..end],
            &rhs.coeff(0)[start..end],
            &rhs.coeff(1)[start..end],
            out_c0,
            out_c1,
        );
    });

    #[cfg(any(test, feature = "test-support"))]
    {
        LAST_EFFECTIVE_SOA_CHUNK.with(|cell| cell.set(Some(chunk_len)));
        LAST_EFFECTIVE_SOA_PARTITIONS.with(|cell| cell.set(Some(_partitions.len())));
    }

    BatchExtField::new([c0, c1])
}

/// Quadratic batch squaring with `chunk_len` elements per rayon task.
#[cfg(feature = "parallel")]
pub(crate) fn batch_square_quadratic_parallel<F, C>(
    xs: &BatchExtField<F, 2>,
    chunk_len: usize,
) -> BatchExtField<F, 2>
where
    F: ConstField + SimdKaratsubaHook + Send + Sync,
    C: ExtConfig<BaseField = F>,
{
    batch_mul_quadratic_parallel::<F, C>(xs, xs, chunk_len)
}

#[cfg(feature = "parallel")]
fn quadratic_chunk<F, C>(a0: &[F], a1: &[F], b0: &[F], b1: &[F], out_c0: &mut [F], out_c1: &mut [F])
where
    F: ConstField + SimdKaratsubaHook,
    C: ExtConfig<BaseField = F>,
{
    debug_assert_eq!(a0.len(), out_c0.len());
    debug_assert_eq!(a0.len(), out_c1.len());
    if let Some((c0, c1)) = F::try_simd_karatsuba::<C>(a0, a1, b0, b1) {
        out_c0.copy_from_slice(&c0);
        out_c1.copy_from_slice(&c1);
        return;
    }

    for i in 0..a0.len() {
        let sum_a = a0[i] + a1[i];
        let sum_b = b0[i] + b1[i];
        let v0 = a0[i] * b0[i];
        let v1 = a1[i] * b1[i];
        let cross = sum_a * sum_b;
        out_c0[i] = v0 + C::mul_by_non_residue(v1);
        out_c1[i] = cross - v0 - v1;
    }
}

/// Cubic batch multiplication with `chunk_len` elements per rayon task.
#[cfg(feature = "parallel")]
pub(crate) fn batch_mul_cubic_parallel<F, C>(
    lhs: &BatchExtField<F, 3>,
    rhs: &BatchExtField<F, 3>,
    chunk_len: usize,
) -> BatchExtField<F, 3>
where
    F: ConstField + SimdKaratsubaHook + Send + Sync,
    C: ExtConfig<BaseField = F>,
{
    assert_eq!(
        lhs.len(),
        rhs.len(),
        "batch_mul_cubic_parallel: length mismatch ({} vs {})",
        lhs.len(),
        rhs.len()
    );

    let len = lhs.len();
    let mut c0 = vec![F::zero(); len];
    let mut c1 = vec![F::zero(); len];
    let mut c2 = vec![F::zero(); len];

    use rayon::prelude::*;
    let chunks = c0
        .par_chunks_mut(chunk_len)
        .zip(c1.par_chunks_mut(chunk_len))
        .zip(c2.par_chunks_mut(chunk_len))
        .enumerate();
    let _partitions = map_pool_tasks(chunks, |(chunk_idx, ((out_c0, out_c1), out_c2))| {
        let start = chunk_idx * chunk_len;
        let end = start + out_c0.len();
        cubic_chunk::<F, C>(
            &lhs.coeff(0)[start..end],
            &lhs.coeff(1)[start..end],
            &lhs.coeff(2)[start..end],
            &rhs.coeff(0)[start..end],
            &rhs.coeff(1)[start..end],
            &rhs.coeff(2)[start..end],
            out_c0,
            out_c1,
            out_c2,
        );
    });

    #[cfg(any(test, feature = "test-support"))]
    {
        LAST_EFFECTIVE_SOA_CHUNK.with(|cell| cell.set(Some(chunk_len)));
        LAST_EFFECTIVE_SOA_PARTITIONS.with(|cell| cell.set(Some(_partitions.len())));
    }

    BatchExtField::new([c0, c1, c2])
}

/// Cubic batch squaring with `chunk_len` elements per rayon task.
#[cfg(feature = "parallel")]
pub(crate) fn batch_square_cubic_parallel<F, C>(
    xs: &BatchExtField<F, 3>,
    chunk_len: usize,
) -> BatchExtField<F, 3>
where
    F: ConstField + SimdKaratsubaHook + Send + Sync,
    C: ExtConfig<BaseField = F>,
{
    batch_mul_cubic_parallel::<F, C>(xs, xs, chunk_len)
}

#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)]
fn cubic_chunk<F, C>(
    a0: &[F],
    a1: &[F],
    a2: &[F],
    b0: &[F],
    b1: &[F],
    b2: &[F],
    out_c0: &mut [F],
    out_c1: &mut [F],
    out_c2: &mut [F],
) where
    F: ConstField + SimdKaratsubaHook,
    C: ExtConfig<BaseField = F>,
{
    debug_assert_eq!(a0.len(), out_c0.len());
    debug_assert_eq!(a0.len(), out_c1.len());
    debug_assert_eq!(a0.len(), out_c2.len());
    if let Some([c0, c1, c2]) = F::try_simd_cubic_karatsuba::<C>(a0, a1, a2, b0, b1, b2) {
        out_c0.copy_from_slice(&c0);
        out_c1.copy_from_slice(&c1);
        out_c2.copy_from_slice(&c2);
        return;
    }

    for i in 0..a0.len() {
        let v0 = a0[i] * b0[i];
        let v1 = a1[i] * b1[i];
        let v2 = a2[i] * b2[i];

        let cross12 = (a1[i] + a2[i]) * (b1[i] + b2[i]);
        let x = cross12 - v1 - v2;

        let cross01 = (a0[i] + a1[i]) * (b0[i] + b1[i]);
        let y = cross01 - v0 - v1;

        let cross02 = (a0[i] + a2[i]) * (b0[i] + b2[i]);
        let z = cross02 - v0 + v1 - v2;

        out_c0[i] = v0 + C::mul_by_non_residue(x);
        out_c1[i] = y + C::mul_by_non_residue(v2);
        out_c2[i] = z;
    }
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use super::*;

    #[test]
    fn parallel_soa_chunks_return_their_kernel_counts() {
        use crate::field::expr::{kernel_counts, reset_kernel_counts};
        use crate::field::matrix::FieldMatrix;
        use crate::gfp::Fp;

        // M31 uses the scalar Karatsuba combine, including the config's hook.
        type F = Fp<2_147_483_647>;
        struct Config;
        impl ExtConfig for Config {
            type BaseField = F;
            const NON_RESIDUE: F = F::new(7);
            fn mul_by_non_residue(x: F) -> F {
                let a = FieldMatrix::new(1, 1, x);
                let b = FieldMatrix::new(1, 1, Self::NON_RESIDUE);
                let product: FieldMatrix<F> = (&a * &b).into();
                product.get(0, 0)
            }
        }

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        fn count_gemms<R>(product: impl FnOnce() -> R) -> u64 {
            reset_kernel_counts();
            product();
            kernel_counts().gemm
        }
        let counts = pool.install(|| {
            let quadratic = BatchExtField::new(std::array::from_fn(|_| vec![F::new(1); 5]));
            let cubic = BatchExtField::new(std::array::from_fn(|_| vec![F::new(1); 5]));
            [
                count_gemms(|| {
                    batch_mul_quadratic_parallel::<F, Config>(&quadratic, &quadratic, 2)
                }),
                count_gemms(|| batch_mul_cubic_parallel::<F, Config>(&cubic, &cubic, 2)),
                count_gemms(|| batch_square_quadratic_parallel::<F, Config>(&quadratic, 2)),
                count_gemms(|| batch_square_cubic_parallel::<F, Config>(&cubic, 2)),
            ]
        });
        assert_eq!(counts, [5, 10, 5, 10]);
    }

    #[test]
    fn library_pool_wait_preserves_soa_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || LAST_EFFECTIVE_SOA_CHUNK.set(Some(7)),
            || LAST_EFFECTIVE_SOA_CHUNK.set(Some(11)),
            last_effective_soa_chunk,
        );
    }

    #[test]
    fn a_dedicated_pool_returns_its_closures_kernel_counts() {
        use crate::field::expr::{kernel_counts, reset_kernel_counts};
        use crate::field::matrix::FieldMatrix;
        use crate::gfp::Fp;
        reset_kernel_counts();
        run_in_dedicated_parallel_pool(NonZeroUsize::new(2), || {
            let a = FieldMatrix::<Fp<7>>::identity(3);
            let _: FieldMatrix<Fp<7>> = (&a * &a + &a).into();
        });
        assert_eq!(kernel_counts().gemm_with_beta, 1);
    }
}

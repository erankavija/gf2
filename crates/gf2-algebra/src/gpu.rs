//! HIP/ROCm host-side dispatcher for the GPU permanent kernels:
//! [`permanent_bipedal3_batch`], `permanent_packed5_batch`, and
//! `permanent_packed7_batch` send a batch to the F_3 / F_5 / F_7 HIP device
//! kernels in `gf2-kernels-hip::permanent` in one kernel launch, one block per
//! matrix. The module exists only under the `hip` Cargo feature; the processor
//! equivalent is `permanent_{bipedal3,packed5,packed7}` per matrix.

use gf2_core::gfp::Fp;

use crate::packed::bipedal3::Bipedal3Matrix;
use crate::packed::{PackedFieldVec, PackedMatrix};

#[cfg(feature = "f5")]
use crate::packed::packed5::Packed5Matrix;

#[cfg(feature = "f7")]
use crate::packed::packed7::Packed7Matrix;

#[cfg(feature = "f7")]
use crate::packed::packed7::{ADD_LUT, MUL_LUT, SUB_LUT};

use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::permanent::permanent_gf3_batch_dispatch;
#[doc(no_inline)]
pub use gf2_kernels_hip::HipError;

/// Reports whether the HIP runtime can query a usable current accelerator.
///
/// The condition is exactly whether `hipMemGetInfo` succeeds for the current
/// device through the kernel crate's safe host wrapper. A missing device,
/// unavailable runtime, or other failed HIP query reports `false`. This probe
/// never panics; it lets a caller refuse a frozen accelerator selection before
/// it builds a batch.
#[must_use]
pub fn has_usable_device() -> bool {
    gf2_kernels_hip::host::device_mem_info().is_ok()
}

#[cfg(feature = "f5")]
use gf2_kernels_hip::permanent::permanent_gf5_batch_dispatch;

#[cfg(feature = "f7")]
use gf2_kernels_hip::permanent::{init_permanent_gf7_from_slices, permanent_gf7_batch_dispatch};

/// Upload the canonical F_7 permanent LUTs for a custom launch.
///
/// Ordinary [`permanent_packed7_batch`] calls this automatically. This is for
/// a caller that uses the lower-level, stream-owned permanent launch boundary
/// and must establish its F_7 precondition itself.
///
/// The LUTs live per device. The call registers them with
/// `gf2_kernels_hip::permanent` and uploads them to the calling thread's
/// current device unless it already holds them; an F_7 launch on any other
/// device uploads them there before its first launch.
///
/// # Errors
///
/// Returns the error of the upload; the next call retries a
/// failed upload.
#[cfg(feature = "f7")]
pub fn initialize_permanent_gf7_luts() -> Result<(), HipError> {
    let upload = || init_permanent_gf7_from_slices(&ADD_LUT, &SUB_LUT, &MUL_LUT);
    #[cfg(test)]
    let upload = || upload_seam::next().unwrap_or_else(upload);
    upload()
}

/// Unit-test seam: scripted statuses stand in for the next LUT uploads on the
/// calling thread.
#[cfg(all(test, feature = "f7"))]
mod upload_seam {
    use std::cell::Cell;

    thread_local! {
        static SCRIPT: Cell<&'static [i32]> = const { Cell::new(&[]) };
    }

    pub(super) fn script(statuses: &'static [i32]) {
        SCRIPT.set(statuses);
    }

    pub(super) fn next() -> Option<Result<(), super::HipError>> {
        let (&code, rest) = SCRIPT.get().split_first()?;
        SCRIPT.set(rest);
        Some(match code {
            0 => Ok(()),
            _ => Err(super::HipError::Hip {
                code,
                context: "scripted upload",
            }),
        })
    }
}

/// A `gf2_kernels_hip::permanent` batch dispatcher over serialised matrices.
type BatchDispatch = fn(&[u8], usize, usize, DeviceId) -> Result<Vec<u64>, HipError>;

/// The permanents `dispatch` computes on device 0 for `matrices`, serialised
/// as one row-major residue byte per entry, or its error.
fn permanents_from<const P: u64, V: PackedFieldVec<Fp<P>>>(
    dispatch: BatchDispatch,
    matrices: &[PackedMatrix<P, V>],
) -> Result<Vec<Fp<P>>, HipError> {
    let n = matrices
        .first()
        .expect("GPU permanent requires a nonempty batch")
        .cols();
    assert!(
        (1..=63).contains(&n),
        "GPU permanent order must be in 1..=63, got {n}"
    );
    let mut host_buf = Vec::with_capacity(matrices.len() * n * n);
    for matrix in matrices {
        assert_eq!(
            (matrix.rows(), matrix.cols()),
            (n, n),
            "GPU permanent matrices must be square and share an order"
        );
        host_buf.extend(matrix.to_row_major().iter().map(|x| x.value() as u8));
    }
    Ok(dispatch(&host_buf, n, matrices.len(), DeviceId::default())?
        .into_iter()
        .map(Fp::new)
        .collect())
}

/// Compute permanents for a batch of `n × n` matrices over **F_3** on the GPU.
///
/// Launches `gf2_kernels_hip::permanent::permanent_gf3_batch_dispatch`, a
/// Ryser/Gray-code walk with Bipedal3 column-sum arithmetic, with one block
/// per matrix, and returns a `Vec<Fp<3>>` of length `M`.
///
/// [`crate::permanent::permanent_bipedal3_batch`] is the processor batch,
/// which takes one to four matrices.
///
/// # Errors
///
/// Returns the [`HipError`] of the first failing HIP call. A caller that
/// answers a [recoverable](HipError::is_recoverable) failure, such as
/// [`HipError::OutOfMemory`], with a processor permanent or a smaller batch
/// gets the same values; every other error is a missing device or a driver
/// failure.
///
/// # Panics
///
/// * If the batch length is outside `1..=i32::MAX`.
/// * If any matrix is not square or `n` differs across the batch.
/// * If `n == 0` or `n > 63` (GPU Gray-walk limit).
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred.
pub fn permanent_bipedal3_batch(matrices: &[Bipedal3Matrix]) -> Result<Vec<Fp<3>>, HipError> {
    permanents_from(permanent_gf3_batch_dispatch, matrices)
}

/// Compute permanents for a batch of `n × n` matrices over **F_5** on the GPU.
///
/// Launches `gf2_kernels_hip::permanent::permanent_gf5_batch_dispatch`, a
/// Ryser/Gray-code walk with byte-arithmetic F_5 column sums, with one block
/// per matrix, and returns a `Vec<Fp<5>>` of length `M`.
///
/// # Errors
///
/// As for [`permanent_bipedal3_batch`].
///
/// # Panics
///
/// As for [`permanent_bipedal3_batch`].
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred.
#[cfg(feature = "f5")]
pub fn permanent_packed5_batch(matrices: &[Packed5Matrix]) -> Result<Vec<Fp<5>>, HipError> {
    permanents_from(permanent_gf5_batch_dispatch, matrices)
}

/// Compute permanents for a batch of `n × n` matrices over **F_7** on the GPU.
///
/// Uploads the F_7 LUTs to each device before its first F_7 launch, launches
/// `gf2_kernels_hip::permanent::permanent_gf7_batch_dispatch`, a
/// Ryser/Gray-code walk with LUT-based F_7 column-sum arithmetic, with one
/// block per matrix, and returns a `Vec<Fp<7>>` of length `M`.
///
/// The processor single-word path [`crate::permanent::permanent_packed7`]
/// is limited to `n <= 16 = Packed7::LANES`; the GPU path supports `n <= 63`.
///
/// # Errors
///
/// As for [`permanent_bipedal3_batch`], and the error of
/// [`initialize_permanent_gf7_luts`] when the LUT upload fails.
///
/// # Panics
///
/// As for [`permanent_bipedal3_batch`].
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred, plus a 3 × 64 KiB LUT upload per device on its first F_7
/// launch.
#[cfg(feature = "f7")]
pub fn permanent_packed7_batch(matrices: &[Packed7Matrix]) -> Result<Vec<Fp<7>>, HipError> {
    let upload_and_dispatch: BatchDispatch = |host_buf, n, m, device_id| {
        initialize_permanent_gf7_luts()?;
        permanent_gf7_batch_dispatch(host_buf, n, m, device_id)
    };
    permanents_from(upload_and_dispatch, matrices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_by_one() -> [Bipedal3Matrix; 1] {
        [Bipedal3Matrix::from_row_major(1, 1, &[Fp::new(1)])]
    }

    #[test]
    fn a_batch_reaches_the_dispatcher_as_row_major_residue_bytes() {
        fn check_batch(
            bytes: &[u8],
            n: usize,
            m: usize,
            _: DeviceId,
        ) -> Result<Vec<u64>, HipError> {
            assert_eq!((bytes, n, m), (&[0, 1, 2, 1, 2, 2, 0, 1][..], 2, 2));
            Ok(vec![2, 4])
        }
        let matrices = [[0, 1, 2, 1], [2, 2, 0, 1]]
            .map(|rows| Bipedal3Matrix::from_row_major(2, 2, &rows.map(Fp::new)));

        let permanents = permanents_from(check_batch, &matrices).unwrap();

        assert_eq!(permanents, [Fp::new(2), Fp::new(1)]);
    }

    #[test]
    fn a_batch_of_order_63_reaches_the_dispatcher() {
        fn check_order(
            bytes: &[u8],
            n: usize,
            m: usize,
            _: DeviceId,
        ) -> Result<Vec<u64>, HipError> {
            assert_eq!((bytes.len(), n, m), (63 * 63, 63, 1));
            Ok(vec![2])
        }
        let matrix = Bipedal3Matrix::from_row_major(63, 63, &[Fp::new(0); 63 * 63]);
        assert_eq!(
            permanents_from(check_order, &[matrix]),
            Ok(vec![Fp::new(2)])
        );
    }

    #[test]
    #[should_panic(expected = "must be square and share an order")]
    fn a_batch_of_mixed_orders_panics_before_the_dispatch() {
        let two_by_two = Bipedal3Matrix::from_row_major(2, 2, &[Fp::new(1); 4]);
        let [one_by_one] = one_by_one();
        let _ = permanents_from(driver_failure, &[one_by_one, two_by_two]);
    }

    fn exhausted_device(_: &[u8], _: usize, _: usize, _: DeviceId) -> Result<Vec<u64>, HipError> {
        Err(HipError::OutOfMemory {
            device_id: DeviceId::default(),
            bytes_requested: 1 << 40,
        })
    }

    fn driver_failure(_: &[u8], _: usize, _: usize, _: DeviceId) -> Result<Vec<u64>, HipError> {
        Err(HipError::Hip {
            code: 700,
            context: "hipDeviceSynchronize",
        })
    }

    /// A recoverable upload failure (`hipErrorOutOfMemory`) is retried by
    /// the next call instead of being returned for the life of the process.
    #[cfg(feature = "f7")]
    #[test]
    fn a_failed_lut_upload_is_retried_by_the_next_call() {
        upload_seam::script(&[2, 0]);
        assert_eq!(
            initialize_permanent_gf7_luts().map_err(|error| error.code()),
            Err(2)
        );
        assert_eq!(initialize_permanent_gf7_luts(), Ok(()));
    }

    #[test]
    fn a_recoverable_dispatch_failure_is_returned_as_a_value() {
        let result = permanents_from(exhausted_device, &one_by_one());
        assert!(
            matches!(&result, Err(error @ HipError::OutOfMemory { .. }) if error.is_recoverable()),
            "an exhausted device reaches the caller as a recoverable error"
        );
    }

    #[test]
    fn a_fatal_dispatch_failure_is_returned_as_a_value() {
        let result = permanents_from(driver_failure, &one_by_one());
        assert!(
            matches!(&result, Err(error @ HipError::Hip { code: 700, .. }) if !error.is_recoverable()),
            "a driver failure reaches the caller as a fatal error"
        );
    }
}

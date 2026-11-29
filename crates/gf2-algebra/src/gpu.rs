//! HIP/ROCm host-side dispatcher for the GPU permanent kernels:
//! [`permanent_batch_bipedal3`], [`permanent_batch_bipedal5`], and
//! [`permanent_batch_bipedal7`] send a batch to the F_3 / F_5 / F_7 HIP device
//! kernels in `gf2-kernels-hip::permanent` in one kernel launch, one block per
//! matrix. The module exists only under the `hip` Cargo feature; the processor
//! equivalent is `permanent_bipedal{3,5,7}` per matrix.

#[cfg(feature = "f7")]
use std::sync::OnceLock;

use gf2_core::gfp::Fp;

use crate::packed::bipedal3::Bipedal3Matrix;

#[cfg(feature = "f5")]
use crate::packed::packed5::Packed5Matrix;

#[cfg(feature = "f7")]
use crate::packed::packed7::Packed7Matrix;

#[cfg(feature = "f7")]
use crate::packed::packed7::{ADD_LUT, MUL_LUT, SUB_LUT};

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

/// HIP return code of the one-time F_7 device LUT upload (0 on success). A
/// failure is memoised and returned by every [`permanent_batch_bipedal7`]
/// call.
#[cfg(feature = "f7")]
static GF7_ONCE: OnceLock<i32> = OnceLock::new();

/// Initialise the canonical F_7 permanent LUTs once for a custom launch.
///
/// Ordinary [`permanent_batch_bipedal7`] calls this automatically. This is for
/// a caller that uses the lower-level, stream-owned permanent launch boundary
/// and must establish its F_7 precondition itself.
///
/// # Errors
///
/// Returns the non-zero HIP status from the one-time LUT upload. A failed
/// upload is memoised for the process, so later calls return the same status.
#[cfg(feature = "f7")]
pub fn initialise_permanent_gf7_luts() -> Result<(), i32> {
    let rc = *GF7_ONCE.get_or_init(init_gf7_luts_safe);
    if rc == 0 {
        Ok(())
    } else {
        Err(rc)
    }
}

/// Upload the F_7 LUTs to device memory and return the HIP rc.
#[cfg(feature = "f7")]
fn init_gf7_luts_safe() -> i32 {
    init_permanent_gf7_from_slices(&ADD_LUT, &SUB_LUT, &MUL_LUT)
}

fn check_gpu_order(first: Option<usize>) {
    let n = first.expect("GPU permanent requires a nonempty batch");
    assert!(
        (1..=63).contains(&n),
        "GPU permanent order must be in 1..=63, got {n}"
    );
}

/// A `gf2_kernels_hip::permanent` batch dispatcher over serialised matrices.
type BatchDispatch = fn(&[u8], usize, usize) -> Result<Vec<u64>, HipError>;

/// The `m` permanents `dispatch` computes for the `n × n` matrices in
/// `host_buf`, or its error.
fn permanents_from<const P: u64>(
    dispatch: BatchDispatch,
    host_buf: &[u8],
    n: usize,
    m: usize,
) -> Result<Vec<Fp<P>>, HipError> {
    Ok(dispatch(host_buf, n, m)?
        .into_iter()
        .map(Fp::<P>::new)
        .collect())
}

/// Serialise a slice of [`Bipedal3Matrix`] into the permanent kernel byte ABI.
///
/// Each matrix contributes `n * n` row-major bytes with values in `{0, 1, 2}`.
/// The returned dimension is the common matrix order.
///
/// # Panics
///
/// Panics if `matrices` is empty, or a matrix has a shape different from the
/// first matrix's square shape.
///
/// # Complexity
///
/// `O(M * n^2)` time and bytes for `M` matrices of order `n`.
pub fn serialise_permanent_bipedal3(matrices: &[Bipedal3Matrix]) -> (Vec<u8>, usize) {
    assert!(
        !matrices.is_empty(),
        "serialise_permanent_bipedal3: matrices must not be empty"
    );
    let n = matrices[0].cols();
    let m = matrices.len();
    let mut buf = Vec::with_capacity(m * n * n);
    for mat in matrices {
        assert_eq!(
            mat.rows(),
            n,
            "serialise_permanent_bipedal3: matrices must be square"
        );
        assert_eq!(
            mat.cols(),
            n,
            "serialise_permanent_bipedal3: matrices must share an order"
        );
        for i in 0..n {
            for j in 0..n {
                buf.push(mat.get(i, j).value() as u8);
            }
        }
    }
    (buf, n)
}

/// Serialise a slice of [`Packed5Matrix`] into the permanent kernel byte ABI.
///
/// Each matrix contributes `n * n` row-major bytes with values in
/// `{0, 1, 2, 3, 4}`. The returned dimension is the common matrix order.
///
/// # Panics
///
/// Panics if `matrices` is empty, or a matrix has a shape different from the
/// first matrix's square shape.
///
/// # Complexity
///
/// `O(M * n^2)` time and bytes for `M` matrices of order `n`.
#[cfg(feature = "f5")]
pub fn serialise_permanent_packed5(matrices: &[Packed5Matrix]) -> (Vec<u8>, usize) {
    assert!(
        !matrices.is_empty(),
        "serialise_permanent_packed5: matrices must not be empty"
    );
    let n = matrices[0].cols();
    let m = matrices.len();
    let mut buf = Vec::with_capacity(m * n * n);
    for mat in matrices {
        assert_eq!(
            mat.rows(),
            n,
            "serialise_permanent_packed5: matrices must be square"
        );
        assert_eq!(
            mat.cols(),
            n,
            "serialise_permanent_packed5: matrices must share an order"
        );
        for i in 0..n {
            for j in 0..n {
                buf.push(mat.get(i, j).value() as u8);
            }
        }
    }
    (buf, n)
}

/// Serialise a slice of [`Packed7Matrix`] into the permanent kernel byte ABI.
///
/// Each matrix contributes `n * n` row-major bytes with values in
/// `{0, 1, 2, 3, 4, 5, 6}`. The returned dimension is the common matrix order.
///
/// # Panics
///
/// Panics if `matrices` is empty, or a matrix has a shape different from the
/// first matrix's square shape.
///
/// # Complexity
///
/// `O(M * n^2)` time and bytes for `M` matrices of order `n`.
#[cfg(feature = "f7")]
pub fn serialise_permanent_packed7(matrices: &[Packed7Matrix]) -> (Vec<u8>, usize) {
    assert!(
        !matrices.is_empty(),
        "serialise_permanent_packed7: matrices must not be empty"
    );
    let n = matrices[0].cols();
    let m = matrices.len();
    let mut buf = Vec::with_capacity(m * n * n);
    for mat in matrices {
        assert_eq!(
            mat.rows(),
            n,
            "serialise_permanent_packed7: matrices must be square"
        );
        assert_eq!(
            mat.cols(),
            n,
            "serialise_permanent_packed7: matrices must share an order"
        );
        for i in 0..n {
            for j in 0..n {
                buf.push(mat.get(i, j).value() as u8);
            }
        }
    }
    (buf, n)
}

/// Compute permanents for a batch of `n × n` matrices over **F_3** on the GPU.
///
/// Launches `gf2_kernels_hip::permanent::compute_permanent_gf3_batch`, a
/// Ryser/Gray-code walk with Bipedal3 column-sum arithmetic, with one block
/// per matrix, and returns a `Vec<Fp<3>>` of length `M`.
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
/// * If `matrices` is empty.
/// * If any matrix is not square or `n` differs across the batch.
/// * If `n == 0` or `n > 63` (GPU Gray-walk limit).
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred.
pub fn permanent_batch_bipedal3(matrices: &[Bipedal3Matrix]) -> Result<Vec<Fp<3>>, HipError> {
    check_gpu_order(matrices.first().map(Bipedal3Matrix::cols));
    let (host_buf, n) = serialise_permanent_bipedal3(matrices);
    permanents_from(permanent_gf3_batch_dispatch, &host_buf, n, matrices.len())
}

/// Compute permanents for a batch of `n × n` matrices over **F_5** on the GPU.
///
/// Launches `gf2_kernels_hip::permanent::compute_permanent_gf5_batch`, a
/// Ryser/Gray-code walk with byte-arithmetic F_5 column sums, with one block
/// per matrix, and returns a `Vec<Fp<5>>` of length `M`.
///
/// # Errors
///
/// As for [`permanent_batch_bipedal3`].
///
/// # Panics
///
/// * If `matrices` is empty.
/// * If any matrix is not square or `n` differs across the batch.
/// * If `n == 0` or `n > 63`.
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred.
#[cfg(feature = "f5")]
pub fn permanent_batch_bipedal5(matrices: &[Packed5Matrix]) -> Result<Vec<Fp<5>>, HipError> {
    check_gpu_order(matrices.first().map(Packed5Matrix::cols));
    let (host_buf, n) = serialise_permanent_packed5(matrices);
    permanents_from(permanent_gf5_batch_dispatch, &host_buf, n, matrices.len())
}

/// Compute permanents for a batch of `n × n` matrices over **F_7** on the GPU.
///
/// Initialises the F_7 device LUTs once per process, launches
/// `gf2_kernels_hip::permanent::compute_permanent_gf7_batch`, a
/// Ryser/Gray-code walk with LUT-based F_7 column-sum arithmetic, with one
/// block per matrix, and returns a `Vec<Fp<7>>` of length `M`.
///
/// The processor single-word path [`crate::permanent::permanent_bipedal7`]
/// is limited to `n <= 16 = Packed7::LANES`; the GPU path supports `n <= 63`.
///
/// # Errors
///
/// As for [`permanent_batch_bipedal3`], and the memoised error of
/// [`initialise_permanent_gf7_luts`] when the LUT upload failed.
///
/// # Panics
///
/// * If `matrices` is empty.
/// * If any matrix is not square or `n` differs across the batch.
/// * If `n == 0` or `n > 63`.
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix. Host overhead: `O(M · n^2)` bytes
/// transferred, plus a one-time 3 × 64 KiB LUT upload.
#[cfg(feature = "f7")]
pub fn permanent_batch_bipedal7(matrices: &[Packed7Matrix]) -> Result<Vec<Fp<7>>, HipError> {
    check_gpu_order(matrices.first().map(Packed7Matrix::cols));
    let (host_buf, n) = serialise_permanent_packed7(matrices);
    initialise_permanent_gf7_luts().map_err(|code| HipError::Hip {
        code,
        context: "init_permanent_gf7",
    })?;
    permanents_from(permanent_gf7_batch_dispatch, &host_buf, n, matrices.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_serialisation_is_canonical_row_major_bytes() {
        let data = [
            Fp::<3>::new(0),
            Fp::<3>::new(1),
            Fp::<3>::new(2),
            Fp::<3>::new(1),
        ];
        let matrix = Bipedal3Matrix::from_row_major(&data, 2, 2);

        let (bytes, n) = serialise_permanent_bipedal3(&[matrix]);

        assert_eq!(n, 2);
        assert_eq!(bytes, [0, 1, 2, 1]);
    }

    fn exhausted_device(_: &[u8], _: usize, _: usize) -> Result<Vec<u64>, HipError> {
        Err(HipError::OutOfMemory {
            device_id: 0,
            bytes_requested: 1 << 40,
        })
    }

    fn driver_failure(_: &[u8], _: usize, _: usize) -> Result<Vec<u64>, HipError> {
        Err(HipError::Hip {
            code: 700,
            context: "hipDeviceSynchronize",
        })
    }

    #[test]
    fn a_recoverable_dispatch_failure_is_returned_as_a_value() {
        let result = permanents_from::<3>(exhausted_device, &[1], 1, 1);
        assert!(
            matches!(&result, Err(error @ HipError::OutOfMemory { .. }) if error.is_recoverable()),
            "an exhausted device reaches the caller as a recoverable error"
        );
    }

    #[test]
    fn a_fatal_dispatch_failure_is_returned_as_a_value() {
        let result = permanents_from::<5>(driver_failure, &[1], 1, 1);
        assert!(
            matches!(&result, Err(error @ HipError::Hip { code: 700, .. }) if !error.is_recoverable()),
            "a driver failure reaches the caller as a fatal error"
        );
    }
}

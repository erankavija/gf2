//! FFI shims and host wrappers for the F_3, F_5 and F_7 permanent kernels
//! under `hip/permanent/`. Every kernel accepts matrix dimensions
//! `1 <= n <= 63`.

use std::collections::BTreeSet;
use std::ffi::c_int;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::host::{current_device, on_device, DeviceBuffer, DeviceId};
use crate::{check_hip, check_kernel_sizes, HipError};

extern "C" {
    /// Enqueues the F_3 batch kernel; [`launch_batch`] states the contract of
    /// this and the F_5 and F_7 entries.
    fn permanent_bipedal3_hip_batch(
        matrices_ptr: *const u8,
        n: c_int,
        m: c_int,
        out_ptr: *mut u64,
    ) -> c_int;

    fn permanent_bipedal5_hip_batch(
        matrices_ptr: *const u8,
        n: c_int,
        m: c_int,
        out_ptr: *mut u64,
    ) -> c_int;

    /// Copies the host F_7 ADD/SUB/MUL LUTs (65536 bytes each) to the device
    /// symbols `d_ADD_LUT`, `d_SUB_LUT` and `d_MUL_LUT`.
    ///
    /// Returns 0 on success (`hipSuccess`), a non-zero HIP error code otherwise.
    fn permanent_bipedal7_hip_init(
        host_add_lut: *const u8,
        host_sub_lut: *const u8,
        host_mul_lut: *const u8,
    ) -> c_int;

    fn permanent_bipedal7_hip_batch(
        matrices_ptr: *const u8,
        n: c_int,
        m: c_int,
        out_ptr: *mut u64,
    ) -> c_int;

    /// Sums all 65536 bytes of the device `d_MUL_LUT` in a single thread and
    /// stores the `u64` result to `*out_ptr`, a device pointer.
    ///
    /// Returns 0 on success (`hipSuccess`), a non-zero HIP error code otherwise.
    fn permanent_bipedal7_hip_lut_checksum(out_ptr: *mut u64) -> c_int;
}

/// The F_7 LUTs live in per-device symbols. An F_7 launch on a device that does
/// not hold them uploads the LUTs registered by
/// [`init_permanent_gf7_from_slices`] there first, or refuses when none are
/// registered.
struct Gf7Luts {
    source: Option<[&'static [u8; 65536]; 3]>,
    /// The devices that hold the LUTs.
    uploaded: BTreeSet<DeviceId>,
}

static GF7_LUTS: Mutex<Gf7Luts> = Mutex::new(Gf7Luts {
    source: None,
    uploaded: BTreeSet::new(),
});

impl Gf7Luts {
    /// Ensures that `device` holds the LUTs, uploading the registered ones with
    /// `upload` when it does not. The next call retries a failed upload.
    fn ready(
        &mut self,
        device: DeviceId,
        upload: impl FnOnce([&[u8; 65536]; 3]) -> Result<(), HipError>,
    ) -> Result<(), HipError> {
        if !self.uploaded.contains(&device) {
            upload(self.source.ok_or(HipError::Gf7LutsUnregistered)?)?;
            self.uploaded.insert(device);
        }
        Ok(())
    }
}

fn gf7_luts() -> MutexGuard<'static, Gf7Luts> {
    GF7_LUTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`Gf7Luts::ready`] on `device`, uploading with `device` selected.
fn gf7_luts_ready(luts: &mut Gf7Luts, device: DeviceId) -> Result<(), HipError> {
    luts.ready(device, |[add, sub, mul]| {
        on_device(device, || {
            // SAFETY: the three references are 65 536-byte host LUTs, read by the
            // synchronous `hipMemcpyToSymbol` uploads.
            let code =
                unsafe { permanent_bipedal7_hip_init(add.as_ptr(), sub.as_ptr(), mul.as_ptr()) };
            check_hip(code, "permanent_bipedal7_hip_init")
        })
    })
}

/// The signature the three batch entries share.
type BatchKernel = unsafe extern "C" fn(*const u8, c_int, c_int, *mut u64) -> c_int;

/// Enqueues the batch kernel of `field` on the default stream of `device`. An
/// F_7 launch uploads the registered LUTs to `device` first when it does not
/// hold them.
///
/// # Safety
///
/// - `matrices_ptr` must be a device allocation of at least `m * n * n` bytes:
///   `m` consecutive row-major matrices of canonical field values.
/// - `out_ptr` must be a device allocation of at least `m` words; word `i`
///   receives the permanent of matrix `i`.
/// - `n` must satisfy `1 <= n <= 63`, and `m >= 1`.
/// - `device` must be the current device.
/// - Both allocations must outlive the queued work.
unsafe fn launch_batch(
    field: PermanentField,
    device: DeviceId,
    matrices_ptr: *const u8,
    n: c_int,
    m: c_int,
    out_ptr: *mut u64,
) -> Result<(), HipError> {
    let (launch, context): (BatchKernel, _) = match field {
        PermanentField::F3 => (permanent_bipedal3_hip_batch, "permanent_bipedal3_hip_batch"),
        PermanentField::F5 => (permanent_bipedal5_hip_batch, "permanent_bipedal5_hip_batch"),
        PermanentField::F7 => {
            gf7_luts_ready(&mut gf7_luts(), device)?;
            (permanent_bipedal7_hip_batch, "permanent_bipedal7_hip_batch")
        }
    };
    // SAFETY: the three entries share the contract the caller upholds, and
    // `device` holds the LUTs an F_7 kernel reads.
    let code = unsafe { launch(matrices_ptr, n, m, out_ptr) };
    check_hip(code, context)
}

/// Enqueues a default-stream kernel that sums all 65 536 bytes of the device
/// `d_MUL_LUT` into `*out_ptr`.
///
/// The launch initialises the HIP runtime implicitly and fails when no device
/// is usable. The sum is meaningful only after
/// [`init_permanent_gf7_from_slices`] has succeeded.
///
/// # Errors
///
/// Returns the launch error.
///
/// # Safety
///
/// `out_ptr` must be a valid device allocation of at least 8 bytes whenever a
/// HIP device is visible. Only the kernel dereferences `out_ptr`; with no
/// visible device the launch fails before the kernel runs and `out_ptr` may be
/// any value, including null.
pub unsafe fn compute_lut_checksum_gpu(out_ptr: *mut u64) -> Result<(), HipError> {
    // SAFETY: the host wrapper only passes `out_ptr` as a launch argument; the
    // kernel dereferences it, and runs only on a visible device, where the
    // caller guarantees it is a valid device allocation. The launch needs no
    // prior runtime state and reports an unusable device as a status.
    let code = unsafe { permanent_bipedal7_hip_lut_checksum(out_ptr) };
    check_hip(code, "permanent_bipedal7_hip_lut_checksum")
}

/// Registers the three 65 536-byte F_7 LUTs for upload to every F_7 launch
/// device and uploads them to the calling thread's current device unless it
/// already holds them.
///
/// The LUTs are caller-supplied because `gf2-algebra`, which owns them, depends
/// on this crate through its `hip` feature. The call initialises the HIP
/// runtime implicitly.
///
/// # Errors
///
/// Returns the device query, selection or upload error, which reports an
/// unusable device. The next call or launch on that device retries a failed
/// upload.
pub fn init_permanent_gf7_from_slices(
    add_lut: &'static [u8; 65536],
    sub_lut: &'static [u8; 65536],
    mul_lut: &'static [u8; 65536],
) -> Result<(), HipError> {
    let device = current_device()?;
    let mut luts = gf7_luts();
    luts.source = Some([add_lut, sub_lut, mul_lut]);
    gf7_luts_ready(&mut luts, device)
}

/// Field of a permanent batch kernel.
#[derive(Clone, Copy)]
enum PermanentField {
    F3,
    F5,
    /// The LUTs must be registered first.
    F7,
}

/// Uploads `m` row-major `n×n` byte matrices, runs the kernel of `field` on the
/// default stream of `device_id`, and returns the `m` permanents.
fn permanent_batch_dispatch(
    name: &str,
    field: PermanentField,
    host_matrices: &[u8],
    n: usize,
    m: usize,
    device_id: DeviceId,
) -> Result<Vec<u64>, HipError> {
    assert!(
        (1..=63).contains(&n),
        "{name}: n must be in 1..=63, got n = {n}"
    );
    assert!(m >= 1, "{name}: m must be >= 1");
    check_kernel_sizes(&[m]);
    let bytes = m
        .checked_mul(n * n)
        .expect("permanent batch byte count exceeds usize");
    assert_eq!(
        host_matrices.len(),
        bytes,
        "{name}: matrix batch size mismatch"
    );

    let device = crate::host::DefaultStream::select(device_id)?;
    drop(device.target().state().admit()?);
    let d_mat = DeviceBuffer::<u8>::new(bytes, device_id)?;
    let d_out = DeviceBuffer::<u64>::new(m, device_id)?;
    device.run([d_mat.owner(), d_out.owner()], || {
        d_mat.copy_from_host(host_matrices)?;

        // SAFETY: d_mat and d_out are live device allocations of `m * n * n`
        // bytes and `m` words, `n` and `m` are validated above, and `device` keeps
        // `device_id` current.
        unsafe {
            launch_batch(
                field,
                device_id,
                d_mat.as_ptr().cast(),
                n as c_int,
                m as c_int,
                d_out.as_mut_ptr().cast(),
            )
        }
    })?;

    let mut out = vec![0u64; m];
    d_out.copy_to_host(&mut out)?;
    Ok(out)
}

/// Runs the F_3 permanent GPU kernel on `m` row-major `n×n` matrices of GF(3)
/// values (`0..=2`) on `device_id` and returns the `m` permanents modulo 3.
///
/// # Errors
///
/// Returns the allocation, transfer or launch error. Device memory exhaustion
/// returns [`HipError::OutOfMemory`].
/// A failed device wait retains pending default-stream storage for the life of the
/// process. Later default-stream submissions and device waits on that device return
/// the saved cause.
///
/// # Panics
///
/// Panics if `n` is outside `1..=63`, `m` is outside `1..=i32::MAX`,
/// or `host_matrices.len()` differs from the required `m * n * n` bytes.
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix.
pub fn permanent_gf3_batch_dispatch(
    host_matrices: &[u8],
    n: usize,
    m: usize,
    device_id: DeviceId,
) -> Result<Vec<u64>, HipError> {
    permanent_batch_dispatch(
        "permanent_gf3_batch_dispatch",
        PermanentField::F3,
        host_matrices,
        n,
        m,
        device_id,
    )
}

/// Runs the F_5 permanent GPU kernel on `m` row-major `n×n` matrices of GF(5)
/// values (`0..=4`) on `device_id` and returns the `m` permanents modulo 5.
///
/// # Errors
///
/// As for [`permanent_gf3_batch_dispatch`].
///
/// # Panics
///
/// As for [`permanent_gf3_batch_dispatch`].
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix.
pub fn permanent_gf5_batch_dispatch(
    host_matrices: &[u8],
    n: usize,
    m: usize,
    device_id: DeviceId,
) -> Result<Vec<u64>, HipError> {
    permanent_batch_dispatch(
        "permanent_gf5_batch_dispatch",
        PermanentField::F5,
        host_matrices,
        n,
        m,
        device_id,
    )
}

/// Runs the F_7 permanent GPU kernel on `m` row-major `n×n` matrices of GF(7)
/// values (`0..=6`) on `device_id` and returns the `m` permanents modulo 7.
///
/// # Errors
///
/// As for [`permanent_gf3_batch_dispatch`], and
/// [`HipError::Gf7LutsUnregistered`] before [`init_permanent_gf7_from_slices`].
///
/// # Panics
///
/// As for [`permanent_gf3_batch_dispatch`].
///
/// # Complexity
///
/// `O(n · 2^n)` GPU work per matrix.
pub fn permanent_gf7_batch_dispatch(
    host_matrices: &[u8],
    n: usize,
    m: usize,
    device_id: DeviceId,
) -> Result<Vec<u64>, HipError> {
    permanent_batch_dispatch(
        "permanent_gf7_batch_dispatch",
        PermanentField::F7,
        host_matrices,
        n,
        m,
        device_id,
    )
}

#[cfg(test)]
mod dispatch_completion_tests {
    use crate::host::completion::seam;
    use crate::host::DeviceId;

    #[test]
    fn default_gf3_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch(
            "permanent_bipedal3_hip_batch",
            2,
            0,
            || super::permanent_gf3_batch_dispatch(&[0], 1, 1, DeviceId::default()),
        );
    }

    #[test]
    fn default_permanent_retains_operands_after_first_copy_error() {
        seam::check_device_launch("hipMemcpy H2D", 2, 0, || {
            super::permanent_gf3_batch_dispatch(&[0], 1, 1, DeviceId::default())
        });
    }

    #[test]
    fn default_gf5_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch(
            "permanent_bipedal5_hip_batch",
            2,
            0,
            || super::permanent_gf5_batch_dispatch(&[0], 1, 1, DeviceId::default()),
        );
    }

    #[test]
    fn default_gf7_waits_on_every_exit() {
        use gf2_kernels_simd::bipedal::packed7::{ADD7_LUT, MUL7_LUT, SUB7_LUT};
        // hipMemcpyToSymbol writes device-global LUTs that other GF(7) tests read.
        assert_eq!(
            super::init_permanent_gf7_from_slices(&ADD7_LUT, &SUB7_LUT, &MUL7_LUT),
            Ok(())
        );
        seam::check_device_launch("permanent_bipedal7_hip_batch", 2, 0, || {
            super::permanent_gf7_batch_dispatch(&[0], 1, 1, DeviceId::default())
        });
    }
}

#[cfg(test)]
mod gf7_lut_memo_tests {
    //! Tests of the per-device [`Gf7Luts`] memo without a HIP device. Device
    //! ids are injected and the upload is a closure, so device 1 stands in for
    //! a second device on a one-device host: a process-wide memo would let a
    //! launch on device 1 run on LUTs uploaded only to device 0.
    use super::Gf7Luts;
    use crate::host::DeviceId;
    use crate::HipError;
    use std::collections::BTreeSet;

    static LUT: [u8; 65536] = [0; 65536];

    fn registered() -> Gf7Luts {
        Gf7Luts {
            source: Some([&LUT; 3]),
            uploaded: BTreeSet::new(),
        }
    }

    /// A launch on a device without the LUTs uploads them there first, once.
    #[test]
    fn a_launch_on_another_device_uploads_the_luts_there_first() {
        let mut luts = registered();
        assert_eq!(luts.ready(DeviceId::default(), |_| Ok(())), Ok(()));
        let mut uploads = 0;
        assert_eq!(
            luts.ready(DeviceId::new(1), |_| {
                uploads += 1;
                Ok(())
            }),
            Ok(())
        );
        assert_eq!(uploads, 1, "device 1 must receive its own upload");
        for device in [0, 1].map(DeviceId::new) {
            assert_eq!(
                luts.ready(device, |_| unreachable!("the device holds the LUTs")),
                Ok(())
            );
        }
    }

    #[test]
    fn a_launch_is_refused_when_no_luts_are_registered() {
        let mut luts = Gf7Luts {
            source: None,
            uploaded: BTreeSet::new(),
        };
        assert_eq!(
            luts.ready(DeviceId::new(1), |_| unreachable!()),
            Err(HipError::Gf7LutsUnregistered)
        );
    }

    /// A recoverable upload failure is retried by the next call.
    #[test]
    fn a_failed_upload_is_retried_by_the_next_call() {
        let exhausted = HipError::OutOfMemory {
            device_id: DeviceId::default(),
            bytes_requested: 65536,
        };
        let mut luts = registered();
        assert_eq!(
            luts.ready(DeviceId::default(), |_| Err(exhausted.clone())),
            Err(exhausted)
        );
        assert_eq!(luts.ready(DeviceId::default(), |_| Ok(())), Ok(()));
        assert_eq!(
            luts.ready(DeviceId::default(), |_| unreachable!(
                "device 0 holds the LUTs"
            )),
            Ok(())
        );
    }
}

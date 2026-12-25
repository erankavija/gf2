//! F_7 permanent entry points in a process with no visible HIP device: the
//! init entry point needs no caller-established runtime state and reports the
//! missing device as an error carrying the HIP status code, and the LUT checksum launch reports it
//! the same way.

#![cfg(all(feature = "hip", feature = "f7"))]

use gf2_algebra::packed::packed7::{ADD_LUT, MUL_LUT, SUB_LUT};
use gf2_kernels_hip::permanent::{compute_lut_checksum_gpu, init_permanent_gf7_from_slices};
use tuning_campaign_support::transport;

/// `true` in the child that runs `test` with every HIP device hidden. The mask
/// is read once at runtime initialisation, so each case needs its own process.
fn in_no_device_child(test: &str) -> bool {
    let hidden = [("HIP_VISIBLE_DEVICES", "-1".to_owned())];
    transport::in_libtest_child(module_path!(), test, &hidden)
        .expect("the no-device child returns the HIP status")
}

#[test]
fn test_init_permanent_gf7_from_slices_without_device_returns_status() {
    if in_no_device_child("test_init_permanent_gf7_from_slices_without_device_returns_status") {
        let error = init_permanent_gf7_from_slices(&ADD_LUT, &SUB_LUT, &MUL_LUT)
            .expect_err("an upload with no visible device must fail");
        assert_ne!(error.code(), 0);
    }
}

#[test]
#[allow(unsafe_code)] // Launches the checksum kernel.
fn test_compute_lut_checksum_gpu_without_device_returns_status() {
    if in_no_device_child("test_compute_lut_checksum_gpu_without_device_returns_status") {
        // SAFETY: with every device hidden the launch fails before the kernel
        // runs, and only the kernel dereferences the output pointer, so null
        // satisfies the contract's no-visible-device case.
        let error = unsafe { compute_lut_checksum_gpu(std::ptr::null_mut()) }
            .expect_err("a launch with no visible device must fail");
        assert_ne!(error.code(), 0);
    }
}

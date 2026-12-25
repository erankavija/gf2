//! `gf2_algebra::gpu` with every device hidden from the HIP runtime: the batch
//! permanents return the failure as a value and the device probe reports none.
//! The test needs no device, and it is alone in its binary because the runtime
//! reads `HIP_VISIBLE_DEVICES` once, at its first call in the process.

#![cfg(feature = "hip")]

use gf2_algebra::packed::Bipedal3Matrix;
use gf2_core::gfp::Fp;

#[test]
fn a_hidden_device_is_returned_as_a_fatal_error() {
    std::env::set_var("HIP_VISIBLE_DEVICES", "-1");
    let matrix = Bipedal3Matrix::from_row_major(1, 1, &[Fp::<3>::new(1)]);

    let error = gf2_algebra::gpu::permanent_bipedal3_batch(&[matrix])
        .expect_err("no device is visible to the runtime");

    assert_eq!(error.code(), gf2_algebra::gpu::HipError::NoDevice.code());
    assert!(
        !error.is_recoverable(),
        "a missing device stays explicit: {error}"
    );
    assert!(!gf2_algebra::gpu::has_usable_device());
}

//! Device-gated event-timing coverage for the permanent launch boundary.

#![cfg(feature = "hip")]

use std::time::Instant;

use gf2_kernels_hip::host::HipStream;
use gf2_kernels_hip::permanent::{dispatch_permanent_batch_instrumented, PermanentField};

#[test]
#[ignore = "slow: gfx1030 HIP device required for permanent event timing"]
fn permanent_event_timing_reports_phase_spans() {
    if gf2_kernels_hip::host::device_mem_info().is_err() {
        eprintln!("skipping permanent_event_timing_reports_phase_spans: no usable GPU (device_mem_info failed)");
        return;
    }
    // n=16 has a substantial, known 2^16-step Gray walk per matrix without
    // making this device-only timing test impractically long.
    let n = 16usize;
    let m = 1_024usize;
    let matrices: Vec<u8> = (0..m * n * n).map(|index| (index % 3) as u8).collect();
    let stream = HipStream::new().expect("create timing stream");

    let wall_started = Instant::now();
    let dispatch =
        dispatch_permanent_batch_instrumented(PermanentField::F3, &matrices, n, m, &stream)
            .expect("enqueue timed permanent dispatch");
    let (output, timing) = dispatch.finish().expect("finish timed permanent dispatch");
    let wall = wall_started.elapsed();

    assert_eq!(output.len(), m, "one permanent result per input matrix");

    let h2d = timing.h2d.expect("this boundary submitted H2D");
    let kernel = timing.kernel.expect("this boundary submitted a kernel");
    let d2h = timing.d2h.expect("this boundary submitted D2H");
    assert!(
        kernel < wall,
        "kernel-only device span must be smaller than the enclosing synchronous dispatch"
    );
    assert!(
        h2d + kernel + d2h <= wall,
        "serialized device phase spans must fit within the enclosing wall clock"
    );

    assert!(
        timing.device_submission_to_kernel.is_some(),
        "the wrapper-recorded pre-submit-to-kernel-start device span is reported independently"
    );
}

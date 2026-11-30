//! Host submission and blocking readback timing on a warm stream.
#![cfg(feature = "hip")]

use gf2_kernels_hip::{host::HipStream, GpuChaChaAwgn};
use std::time::Instant;

#[test]
#[ignore = "slow: set GF2_BENCH=1 for GPU timing under the host GPU lock"]
fn awgn_healthy_path_indication() {
    if !matches!(std::env::var("GF2_BENCH"), Ok(value) if value != "0") {
        return;
    }

    let stream = HipStream::new().unwrap();
    let generator = GpuChaChaAwgn::new(42, stream.device_id(), 32).unwrap();
    let mut scratch = generator.new_stream_scratch().unwrap();
    let mut out = [0.0; 32];
    const LAUNCHES: usize = 128;
    let mut pipeline = Vec::new();
    let mut blocking = Vec::new();
    for repeat in 0..36 {
        let start = Instant::now();
        for i in 0..LAUNCHES {
            generator
                .enqueue_noise_samples((i * 128) as u128, out.len(), &stream)
                .unwrap();
        }
        let enqueue_ns = start.elapsed().as_nanos() as f64 / LAUNCHES as f64;
        stream.synchronize().unwrap();
        let start = Instant::now();
        generator
            .noise_samples_into_on_stream(0, &mut out, &stream, &mut scratch)
            .unwrap();
        let blocking_ns = start.elapsed().as_nanos() as f64;
        if repeat >= 5 {
            pipeline.push(enqueue_ns);
            blocking.push(blocking_ns);
        }
    }
    for (name, mut samples) in [("enqueue", pipeline), ("blocking", blocking)] {
        samples.sort_by(f64::total_cmp);
        println!(
            "{name} ns/launch  p10 {:.1}  median {:.1}  p90 {:.1}",
            samples[3], samples[15], samples[27]
        );
    }
}

//! Throughput benchmark gate: GPU batch BCJR vs CPU serial BCJR over 64
//! dRM(32,21) SISO decodes, under `GF2_BENCH=1`.

#![cfg(feature = "hip")]

mod common;

use gf2_coding::bcjr::BcjrDecoder;
use gf2_coding::drm::DrmCode;
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::ParityCheckMatrixAccess;
use gf2_kernels_hip::{extract_h_cols, GpuBcjrBatch};
use std::time::Instant;

#[test]
#[ignore = "bench: asserts a 5x GPU speedup over 100 batches of 64 BCJR decodes; set GF2_BENCH=1 on a quiesced gfx1030 host"]
fn test_gpu_cpu_batch64_throughput() {
    skip_unless_bench!(
        "test_gpu_cpu_batch64_throughput",
        "asserts a 5x GPU speedup over CPU serial BCJR"
    );

    let code = DrmCode::drm_32_21();
    let h = code.parity_check_matrix().unwrap();
    let h_cols = extract_h_cols(&h);
    let cpu = BcjrDecoder::new(&h);
    let gpu = GpuBcjrBatch::new(&h_cols, 32, 21, 64).unwrap();

    let batch_size = 64;
    let inputs: Vec<Vec<f32>> = (0..batch_size)
        .map(|idx| {
            (0..32)
                .map(|j| ((idx * 7 + j * 13) % 20) as f32 * 0.3 - 3.0)
                .collect()
        })
        .collect();

    let _ = gpu.decode_batch(&inputs).unwrap();

    let gpu_iters = 100;
    let gpu_start = Instant::now();
    for _ in 0..gpu_iters {
        let _ = gpu.decode_batch(&inputs).unwrap();
    }
    let gpu_elapsed = gpu_start.elapsed();
    let gpu_per_batch = gpu_elapsed / gpu_iters;

    let cpu_iters = 100;
    let cpu_start = Instant::now();
    for _ in 0..cpu_iters {
        for llrs in &inputs {
            let cpu_input: Vec<Llr> = llrs.iter().map(|&v| Llr::new(v)).collect();
            let _ = cpu.decode_siso(&cpu_input);
        }
    }
    let cpu_elapsed = cpu_start.elapsed();
    let cpu_per_batch = cpu_elapsed / cpu_iters;

    let speedup = cpu_per_batch.as_secs_f64() / gpu_per_batch.as_secs_f64();

    eprintln!(
        "\n=== BCJR Batch-64 Throughput ===\n\
         GPU batch: {:.1} ms / 64 decodes ({:.1} us/decode)\n\
         CPU serial: {:.1} ms / 64 decodes ({:.1} us/decode)\n\
         Speedup: {:.1}x\n",
        gpu_per_batch.as_secs_f64() * 1000.0,
        gpu_per_batch.as_secs_f64() * 1_000_000.0 / batch_size as f64,
        cpu_per_batch.as_secs_f64() * 1000.0,
        cpu_per_batch.as_secs_f64() * 1_000_000.0 / batch_size as f64,
        speedup,
    );

    assert!(
        speedup >= 5.0,
        "GPU speedup {:.1}x is below 5x threshold",
        speedup
    );
}

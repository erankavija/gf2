//! CPU/GPU benchmark of BCJR SISO decoding over batches of 64 dRM(32,21)
//! frames: serial [`BcjrDecoder`] against [`GpuBcjrBatch`].

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};
use gf2_coding::bcjr::BcjrDecoder;
use gf2_coding::drm::DrmCode;
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::ParityCheckMatrixAccess;
use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::{extract_h_cols, GpuBcjrBatch};

const BATCH: usize = 64;

fn bench_bcjr_batch(c: &mut Criterion) {
    let h = DrmCode::drm_32_21().parity_check_matrix().unwrap();
    let inputs: Vec<Vec<f32>> = (0..BATCH)
        .map(|i| {
            (0..32)
                .map(|j| ((i * 7 + j * 13) % 20) as f32 * 0.3 - 3.0)
                .collect()
        })
        .collect();
    let llrs: Vec<Vec<Llr>> = inputs
        .iter()
        .map(|frame| frame.iter().map(|&v| Llr::new(v)).collect())
        .collect();

    let mut group = c.benchmark_group("bcjr_drm_32_21");
    group.throughput(Throughput::Elements(BATCH as u64));
    let cpu = BcjrDecoder::new(&h).unwrap();
    group.bench_function("cpu", |b| {
        b.iter(|| {
            for frame in &llrs {
                black_box(cpu.decode_siso(frame));
            }
        })
    });
    match GpuBcjrBatch::new(&extract_h_cols(&h), 32, 21, BATCH, DeviceId::default()) {
        Ok(gpu) => {
            group.bench_function("gpu", |b| {
                b.iter(|| black_box(gpu.decode_batch(&inputs).unwrap()))
            });
        }
        Err(e) => eprintln!("gpu_bcjr_batch: skipping GPU: {e:?}"),
    }
    group.finish();
}

criterion_group!(benches, bench_bcjr_batch);
criterion_main!(benches);

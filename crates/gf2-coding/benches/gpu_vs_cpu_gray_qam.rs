//! CPU/GPU benchmark of the Gray square-QAM max-log demapper:
//! `FastGrayQamDemapper<f32>` against `GpuGrayQamSoftDemapper` across batch
//! sizes and modulation orders.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};

use gf2_coding::llr::Llr;
use gf2_coding::modem::{
    BatchSoftDemapper, DemapInput, DemapMethod, FastGrayQamDemapper, GpuGrayQamSoftDemapper,
};

use gf2_coding::test_support::{gen_batch, spec_for_order};

fn bench_gpu_vs_cpu(c: &mut Criterion) {
    // Moderate range — the crossover is the point of interest, not a
    // saturated sweep.
    let orders = [4usize, 16, 64, 256];
    let batches = [256usize, 1_024, 4_096, 16_384];

    for &order in &orders {
        let spec = spec_for_order(order);
        let m = spec.bits_per_symbol() as usize;

        let mut group = c.benchmark_group(format!("gray_qam_demap_max_log/order={order}"));
        for &batch in &batches {
            group.throughput(Throughput::Elements(batch as u64));
            let (rx_i, rx_q, nv) = gen_batch(order, batch, 0xBEEF_u64);
            let input = DemapInput::<f32> {
                rx_i: &rx_i,
                rx_q: &rx_q,
                gain_i: None,
                gain_q: None,
                noise_var: &nv,
                method: DemapMethod::MaxLog,
            };

            let cpu = FastGrayQamDemapper::<f32>::new(spec.clone()).unwrap();
            let mut out_cpu = vec![Llr::new(0.0); batch * m];
            group.bench_with_input(BenchmarkId::new("cpu", batch), &input, |b, input_ref| {
                b.iter(|| {
                    cpu.demap_llrs(*input_ref, &mut out_cpu);
                    black_box(&out_cpu);
                });
            });

            // Construct GPU demapper per configuration; allocation is
            // outside the timed region, matching the CPU pattern.
            let gpu = match GpuGrayQamSoftDemapper::new(spec.clone(), batch) {
                Ok(g) => g,
                Err(e) => {
                    // No device available — skip the GPU leg rather than
                    // fail the whole bench run.
                    eprintln!(
                        "gpu_vs_cpu_gray_qam: skipping GPU (order={order}, batch={batch}): {e:?}"
                    );
                    continue;
                }
            };
            let mut out_gpu = vec![Llr::new(0.0); batch * m];
            // Warm-up pass (untimed).
            gpu.demap_llrs(input, &mut out_gpu);
            group.bench_with_input(BenchmarkId::new("gpu", batch), &input, |b, input_ref| {
                b.iter(|| {
                    gpu.demap_llrs(*input_ref, &mut out_gpu);
                    black_box(&out_gpu);
                });
            });
        }
        group.finish();
    }
}

criterion_group!(benches, bench_gpu_vs_cpu);
criterion_main!(benches);

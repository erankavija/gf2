//! GPU BCJR against CPU BCJR: the agreement that `ComponentEngine::GpuBcjr`
//! declares for a posteriori LLRs, extrinsic LLRs and turbo decisions.

#![cfg(feature = "hip")]

use gf2_coding::bcjr::BcjrDecoder;
use gf2_coding::drm::DrmCode;
use gf2_coding::llr::Llr;
use gf2_coding::product::{
    ComponentEngine, ExtendedBchComponent, ProductCode, ProductComponent, TurboDecoder,
    TurboDecoderConfig,
};
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel};
use gf2_coding::traits::block::{BlockEncoder, ParityCheckMatrixAccess};
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::{extract_h_cols, GpuBcjrBatch};
use proptest::prelude::*;
use rand::{rngs::StdRng, SeedableRng};

/// Bounds on the LLR difference for the input magnitudes of these tests, up to
/// 10 for Hamming (7,4) and 8 for dRM (32,21).
const HAMMING_BOUND: f32 = 0.01;
const DRM_BOUND: f32 = 0.2;

/// Compares the `(app, extrinsic)` rows of the device with the CPU decoder. A
/// hard decision can then differ only where the magnitude is below `bound`.
fn assert_agree(
    label: &str,
    cpu: &BcjrDecoder,
    inputs: &[Vec<f32>],
    (app, extrinsic): &(Vec<Vec<f32>>, Vec<Vec<f32>>),
    bound: f32,
) {
    assert_eq!((app.len(), extrinsic.len()), (inputs.len(), inputs.len()));
    let largest = |gpu: &[f32], cpu: &[Llr]| {
        assert_eq!(gpu.len(), cpu.len());
        gpu.iter()
            .zip(cpu)
            .map(|(gpu, cpu)| (gpu - cpu.value()).abs())
            .fold(0.0, |a: f32, b| {
                // `f32::max` drops a NaN operand; keep it so the bound check fails.
                if a.is_nan() || b.is_nan() {
                    f32::NAN
                } else {
                    a.max(b)
                }
            })
    };
    let (mut app_gap, mut extrinsic_gap) = (0.0f32, 0.0f32);
    for (frame, input) in inputs.iter().enumerate() {
        let llrs: Vec<Llr> = input.iter().map(|&v| Llr::new(v)).collect();
        let expected = cpu.decode_siso(&llrs);
        let gaps = [
            largest(&app[frame], &expected.app_llrs),
            largest(&extrinsic[frame], &expected.extrinsic_llrs),
        ];
        assert!(
            gaps.iter().all(|gap| *gap < bound),
            "{label}, frame {frame}: a posteriori and extrinsic differ by {gaps:?}"
        );
        app_gap = app_gap.max(gaps[0]);
        extrinsic_gap = extrinsic_gap.max(gaps[1]);
    }
    eprintln!("{label}: a posteriori within {app_gap:e}, extrinsic within {extrinsic_gap:e}");
}

#[test]
fn test_gpu_cpu_hamming74_crosscheck() {
    let h = gf2_core::bitmatrix![
        1, 1, 0, 1, 1, 0, 0;
        1, 0, 1, 1, 0, 1, 0;
        0, 1, 1, 1, 0, 0, 1
    ];
    let h_cols = extract_h_cols(&h);
    let cpu = BcjrDecoder::new(&h).unwrap();
    let gpu = GpuBcjrBatch::new(&h_cols, 7, 4, 32, DeviceId::default()).unwrap();

    let test_vectors: Vec<Vec<f32>> = vec![
        vec![5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0],
        vec![-5.0, -5.0, -5.0, -5.0, -5.0, -5.0, -5.0],
        vec![2.0, -1.5, 3.0, 0.5, -2.0, 1.0, -0.5],
        vec![-3.0, 2.0, 1.0, -1.0, 0.5, -2.5, 3.0],
        vec![1.5, 1.5, -2.0, 2.5, -1.0, 0.8, -1.5],
        vec![4.0, -3.0, 2.0, -1.0, 3.0, -2.0, 1.0],
        vec![-0.5, 0.5, -0.5, 0.5, -0.5, 0.5, -0.5],
        vec![0.1, -0.1, 0.2, -0.3, 0.4, -0.5, 0.6],
        vec![10.0, -10.0, 10.0, -10.0, 10.0, -10.0, 10.0],
        vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0],
        vec![-7.0, -6.0, -5.0, -4.0, -3.0, -2.0, -1.0],
        vec![3.3, -2.2, 1.1, -0.5, 0.5, -1.1, 2.2],
        vec![-1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0],
        vec![8.0, 0.1, -0.1, 0.1, -0.1, 0.1, 8.0],
        vec![0.01, 0.01, 0.01, 0.01, 0.01, 0.01, 0.01],
        vec![-0.01, -0.01, -0.01, -0.01, -0.01, -0.01, -0.01],
        vec![5.0, -5.0, 5.0, -5.0, 0.0, 0.0, 0.0],
        vec![0.0, 0.0, 0.0, 5.0, -5.0, 5.0, -5.0],
        vec![2.5, 2.5, -2.5, -2.5, 2.5, -2.5, 2.5],
        vec![-4.0, 3.0, -2.0, 1.0, 0.0, -1.0, 2.0],
        vec![6.0, -4.0, 2.0, 0.0, -2.0, 4.0, -6.0],
        vec![1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0],
        vec![-8.0, 8.0, -4.0, 4.0, -2.0, 2.0, -1.0],
        vec![3.0, 3.0, 3.0, -3.0, -3.0, -3.0, 0.0],
    ];

    let output = gpu.decode_batch(&test_vectors).unwrap();

    assert_agree("Hamming (7,4)", &cpu, &test_vectors, &output, HAMMING_BOUND);
}

#[test]
fn test_gpu_cpu_drm32_noiseless_crosscheck() {
    let code = DrmCode::drm_32_21();
    let h = code.parity_check_matrix().unwrap();
    let h_cols = extract_h_cols(&h);
    let cpu = BcjrDecoder::new(&h).unwrap();
    let gpu = GpuBcjrBatch::new(&h_cols, 32, 21, 16, DeviceId::default()).unwrap();

    let mut inputs = Vec::new();
    for seed in 0..10u64 {
        let mut msg = BitVec::with_capacity(21);
        for i in 0..21 {
            msg.push_bit(((seed >> (i % 8)) & 1) == 1);
        }
        let cw = code.encode(&msg).unwrap();
        let llrs: Vec<f32> = (0..32)
            .map(|j| if cw.get(j) { -8.0 } else { 8.0 })
            .collect();
        inputs.push(llrs);
    }

    let output = gpu.decode_batch(&inputs).unwrap();

    assert_agree("noiseless dRM (32,21)", &cpu, &inputs, &output, DRM_BOUND);
}

#[test]
fn test_gpu_cpu_drm32_noisy_crosscheck() {
    let code = DrmCode::drm_32_21();
    let h = code.parity_check_matrix().unwrap();
    let h_cols = extract_h_cols(&h);
    let cpu = BcjrDecoder::new(&h).unwrap();
    let gpu = GpuBcjrBatch::new(&h_cols, 32, 21, 16, DeviceId::default()).unwrap();

    let test_vectors: Vec<Vec<f32>> = vec![
        (0..32).map(|j| 1.5 * ((j % 3) as f32 - 1.0)).collect(),
        (0..32)
            .map(|j| 2.0 * (((j * 7 + 3) % 5) as f32 - 2.0) / 2.0)
            .collect(),
        (0..32).map(|j| if j < 16 { 1.0 } else { -1.0 }).collect(),
        (0..32).map(|j| 0.5 * ((j as f32).sin() * 3.0)).collect(),
        (0..32)
            .map(|j| if j % 2 == 0 { 2.5 } else { -1.5 })
            .collect(),
        (0..32).map(|j| ((j * 11 + 5) % 7) as f32 - 3.0).collect(),
        (0..32).map(|j| 0.8 * ((j as f32).cos() * 4.0)).collect(),
        (0..32)
            .map(|j| if j % 4 < 2 { 1.5 } else { -2.0 })
            .collect(),
        (0..32)
            .map(|j| ((j * 3 + 1) % 9) as f32 * 0.5 - 2.0)
            .collect(),
        (0..32).map(|j| 3.0 * ((j as f32) * 0.2).sin()).collect(),
    ];

    let output = gpu.decode_batch(&test_vectors).unwrap();

    assert_agree("noisy dRM (32,21)", &cpu, &test_vectors, &output, DRM_BOUND);
}

#[test]
fn test_gpu_batch64_matches_serial_cpu() {
    let code = DrmCode::drm_32_21();
    let h = code.parity_check_matrix().unwrap();
    let h_cols = extract_h_cols(&h);
    let cpu = BcjrDecoder::new(&h).unwrap();
    let gpu = GpuBcjrBatch::new(&h_cols, 32, 21, 64, DeviceId::default()).unwrap();

    let inputs: Vec<Vec<f32>> = (0..64)
        .map(|idx| {
            (0..32)
                .map(|j| {
                    let v = ((idx * 7 + j * 13) % 20) as f32 - 10.0;
                    v * 0.3
                })
                .collect()
        })
        .collect();

    let output = gpu.decode_batch(&inputs).unwrap();

    assert_agree("batch of 64", &cpu, &inputs, &output, DRM_BOUND);
}

#[test]
fn test_gpu_turbo_ebch16_convergence() {
    let component = ExtendedBchComponent::ebch_16_11();
    let product = ProductCode::new(component.clone());
    let config = TurboDecoderConfig {
        max_iterations: 5,
        engine: ComponentEngine::GpuBcjr,
        ..TurboDecoderConfig::default()
    };
    let decoder = TurboDecoder::with_config(component, config).unwrap();

    // All-zero codeword with high-confidence LLRs
    let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
    let result = decoder.decode(&llrs);

    assert!(
        result.converged,
        "GPU BCJR turbo decoder should converge on high-SNR all-zeros"
    );
    assert_eq!(result.decoded_bits.len(), product.k());
    assert_eq!(
        result.decoded_bits.count_ones(),
        0,
        "Decoded message should be all zeros"
    );
}

proptest! {
    #[test]
    fn prop_gpu_cpu_hamming74_equivalence(
        llrs in proptest::collection::vec(-10.0f32..10.0f32, 7..=7)
    ) {
        let h = gf2_core::bitmatrix![
            1, 1, 0, 1, 1, 0, 0;
            1, 0, 1, 1, 0, 1, 0;
            0, 1, 1, 1, 0, 0, 1
        ];
        let h_cols = extract_h_cols(&h);
        let cpu = BcjrDecoder::new(&h).unwrap();
        let gpu = GpuBcjrBatch::new(&h_cols, 7, 4, 4, DeviceId::default()).unwrap();

        let inputs = [llrs];
        let output = gpu.decode_batch(&inputs).unwrap();
        assert_agree("random Hamming (7,4)", &cpu, &inputs, &output, HAMMING_BOUND);
    }
}

/// Batches of one frame, one below and at the capacity of the decoder.
#[test]
fn gpu_batches_match_serial_cpu() {
    let h = DrmCode::drm_32_21().parity_check_matrix().unwrap();
    let cpu = BcjrDecoder::new(&h).unwrap();
    let gpu = GpuBcjrBatch::new(&extract_h_cols(&h), 32, 21, 16, DeviceId::default()).unwrap();
    for (seed, batch_size) in [1, 2, 15, 16].into_iter().enumerate() {
        let inputs: Vec<Vec<f32>> = (0..batch_size)
            .map(|i| {
                (0..32)
                    .map(|j| ((seed * 7 + i * 13 + j * 11) % 20) as f32 * 0.3 - 3.0)
                    .collect()
            })
            .collect();
        let output = gpu.decode_batch(&inputs).unwrap();
        assert_agree(
            &format!("batch of {batch_size}"),
            &cpu,
            &inputs,
            &output,
            DRM_BOUND,
        );
    }
}

/// Decodes noisy frames of the product of `component` at `eb_n0_db` with both
/// engines and compares the decisions and the iteration counts.
fn assert_turbo_agrees<C>(component: C, eb_n0_db: f64, frames: u64)
where
    C: ProductComponent + Clone,
{
    let product = ProductCode::new(component.clone());
    let decoder = |engine| {
        let config = TurboDecoderConfig {
            max_iterations: 6,
            engine,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component.clone(), config).unwrap();
        assert_eq!(decoder.engine(), engine);
        decoder
    };
    let (gpu, cpu) = (
        decoder(ComponentEngine::GpuBcjr),
        decoder(ComponentEngine::Bcjr),
    );
    let mut longest = 0;
    for seed in 0..frames {
        let mut rng = StdRng::seed_from_u64(seed);
        let message = BitVec::random(product.k(), &mut rng);
        let codeword = product.encode(&message).unwrap();
        let llrs = BpskAwgnChannel.transmit_and_demodulate(
            &codeword,
            EbN0Db(eb_n0_db),
            product.rate(),
            &mut rng,
        );
        let (gpu, cpu) = (gpu.decode(&llrs), cpu.decode(&llrs));
        assert_eq!(gpu.decoded_bits, cpu.decoded_bits, "frame {seed}: message");
        assert_eq!(gpu.iterations, cpu.iterations, "frame {seed}: iterations");
        assert_eq!(gpu.converged, cpu.converged, "frame {seed}: converged");
        longest = longest.max(cpu.iterations);
    }
    assert!(longest > 1, "no frame feeds extrinsic LLRs back twice");
}

#[test]
fn turbo_decisions_agree_on_noisy_ebch16_frames() {
    assert_turbo_agrees(ExtendedBchComponent::ebch_16_11(), 2.5, 32);
}

#[test]
fn turbo_decisions_agree_on_noisy_drm32_frames() {
    assert_turbo_agrees(DrmCode::drm_32_21(), 2.5, 4);
}

//! CPU-vs-GPU identity of the 5G NR LDPC BP hard decision: on identical channel
//! LLRs, [`GpuNr5gDecoder`] recovers the same message bits as the CPU 5G NR
//! decoder.

#![cfg(feature = "hip")]

use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig, QuasiCyclicLdpc};
use gf2_coding::Llr;
use gf2_core::BitVec;
use gf2_sim::gpu::nr_5g_ldpc::GpuNr5gDecoder;
use gf2_sim::test_support::AwgnLlrSource;
use gf2_sim::LlrBatch;
use std::sync::Arc;

fn assert_batch_byte_identical(
    dec: &GpuNr5gDecoder,
    decoder: &gf2_kernels_hip::GpuLdpcBp,
    frames: &[Vec<Llr>],
    label: &str,
) {
    let gpu = dec
        .decode_batch(&LlrBatch::new(frames.to_vec()), decoder)
        .expect("gpu nr decode batch");
    assert_eq!(gpu.frames.len(), frames.len(), "{label}: frame count");

    for (frame_idx, (g, channel)) in gpu.frames.iter().zip(frames.iter()).enumerate() {
        let c = dec.cpu_reference_message(channel);
        assert_eq!(
            g.len(),
            c.len(),
            "{label} frame {frame_idx}: message length mismatch ({} vs {})",
            g.len(),
            c.len()
        );
        if *g != c {
            let first = (0..g.len()).find(|&b| g.get(b) != c.get(b));
            panic!(
                "BYTE-IDENTITY VIOLATION {label} frame {frame_idx}: recovered message \
                 differs at first bit {first:?} (gpu={:?}, cpu={:?})",
                first.map(|b| g.get(b)),
                first.map(|b| c.get(b)),
            );
        }
    }
}

#[test]
fn gpu_nr_5g_smoke_byte_identical_to_cpu() {
    let code = Arc::new(QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap());
    let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true);
    let max_iterations = 25usize;
    let dec = GpuNr5gDecoder::new(code.clone(), config, max_iterations);
    let frames_per_batch = 8usize;

    let decoder = dec
        .build_decoder(frames_per_batch)
        .expect("build GPU NR decoder on gfx1030");

    use gf2_coding::traits::block::BlockEncoder;
    let mut msg = BitVec::with_capacity(121);
    for i in 0..121 {
        msg.push_bit(i % 4 == 1);
    }
    let cw = code.encode(&msg).unwrap();

    let mut src = AwgnLlrSource::new(0x23D3_525F_0050_0E5E);
    let frames: Vec<Vec<Llr>> = (0..frames_per_batch)
        .map(|_| src.frame_for_codeword(&cw, 0.85))
        .collect();
    let decoded = frames
        .iter()
        .filter(|frame| dec.cpu_reference_message(frame) == msg)
        .count();
    assert!(
        0 < decoded && decoded < frames_per_batch,
        "{decoded} decoded"
    );

    assert_batch_byte_identical(&dec, &decoder, &frames, "BG2 n=256 k=121 NMS");
}

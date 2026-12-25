//! CPU-vs-GPU identity of the LDPC BP hard decision: on identical channel LLRs
//! the [`GpuLdpcBp`] hard-decision codeword equals the CPU
//! [`LdpcDecoder::decode_to_codeword`] codeword bit for bit under every
//! check-node rule.

#![cfg(feature = "hip")]

use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig, LdpcDecoder};
use gf2_coding::test_support::{
    ldpc_batch_code, ldpc_batch_frames, ldpc_zero_syndrome, LDPC_BATCH_CAP,
};
use gf2_kernels_hip::host::HipStream;
use gf2_sim::gpu::ldpc_bp::GpuLdpcBp;
use gf2_sim::LlrBatch;

#[test]
fn gpu_freezes_each_frame_at_its_first_zero_syndrome() {
    let code = ldpc_batch_code();
    let input = LlrBatch::new(ldpc_batch_frames());
    let stage = |cap, early| {
        GpuLdpcBp::new(
            code.clone(),
            DecoderConfig::new(DecoderAlgorithm::MinSum, early),
            cap,
        )
    };
    let early = stage(LDPC_BATCH_CAP, true);
    let decoder = early.build_decoder(input.frames.len()).unwrap();
    let (words, stops) = early.decode_batch_with_iters(&input, &decoder).unwrap();
    assert_eq!(words.frames.len(), input.frames.len());
    assert_eq!(stops.len(), input.frames.len());

    // Replay each prefix on the device with freezing disabled. This keeps
    // the oracle independent of rounding differences with CPU decoding.
    let mut frozen = vec![false; stops.len()];
    for cap in 1..=LDPC_BATCH_CAP {
        let fixed = stage(cap, false).decode_batch(&input, &decoder).unwrap();
        assert_eq!(fixed.frames.len(), stops.len());
        for (frame, word) in fixed.frames.iter().enumerate() {
            if frozen[frame] {
                continue;
            }
            frozen[frame] = ldpc_zero_syndrome(&code, word);
            if frozen[frame] || cap == LDPC_BATCH_CAP {
                assert_eq!(stops[frame] as usize, cap, "frame {frame}");
                assert_eq!(&words.frames[frame], word, "frame {frame}");
            }
        }
    }
    assert!(stops.iter().any(|&count| (count as usize) < LDPC_BATCH_CAP));
    assert!(frozen.contains(&false));

    let stream = HipStream::new().unwrap();
    let mut scratch = early.build_stream_scratch(&decoder).unwrap();
    let streamed = early
        .decode_batch_with_iters_on_stream(&input, &decoder, &stream, &mut scratch)
        .unwrap();
    assert_eq!(streamed, (words, stops));
}

#[test]
fn gpu_ldpc_hard_decision_byte_identical_to_cpu() {
    let code = ldpc_batch_code();
    let input = LlrBatch::new(ldpc_batch_frames());
    for algorithm in [
        DecoderAlgorithm::MinSum,
        DecoderAlgorithm::NormalizedMinSum(0.75),
        DecoderAlgorithm::OffsetMinSum(0.5),
        DecoderAlgorithm::SumProduct,
    ] {
        let config = DecoderConfig::new(algorithm, true);
        let stage = GpuLdpcBp::new(code.clone(), config, LDPC_BATCH_CAP);
        let decoder = stage.build_decoder(input.frames.len()).unwrap();
        let gpu = stage.decode_batch(&input, &decoder).unwrap();
        assert_eq!(gpu.frames.len(), input.frames.len());

        let mut cpu = LdpcDecoder::with_config(code.clone(), config);
        let mut converged = 0;
        for (frame, (word, llrs)) in gpu.frames.iter().zip(&input.frames).enumerate() {
            let expected = cpu.decode_to_codeword(llrs, LDPC_BATCH_CAP).decoded_bits;
            assert_eq!(word, &expected, "{algorithm:?} frame {frame}");
            converged += usize::from(ldpc_zero_syndrome(&code, word));
        }
        assert!(0 < converged && converged < input.frames.len());
    }
}

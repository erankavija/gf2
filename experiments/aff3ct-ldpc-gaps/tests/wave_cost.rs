//! The fixed-wave counters and the sorted arm of `wave_cost` against the
//! lane route of `LdpcBatchDecoder` and its shared batch contract.

use aff3ct_ldpc_gaps::batch::{config, route_selectors, BatchRoute};
use aff3ct_ldpc_gaps::wave_cost::{iteration_order, ArmSet, WaveCounts};
use gf2_coding::ldpc::{DecodedWord, LdpcBatchDecoder, LdpcCode, LdpcDecoder};
use gf2_coding::llr::Llr;
use gf2_coding::test_support::{
    ldpc_batch_code, ldpc_batch_frames, ldpc_lane_backends, LDPC_BATCH_CAP,
};
use gf2_coding::traits::conformance::{batch_soft_decoder_contract, ConvergenceMix};
use gf2_coding::traits::DecodeOutcome;
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::LANES;

const NORMALIZATION: f32 = 0.75;

fn lane_decoder(code: &LdpcCode, route: BatchRoute, cap: usize) -> LdpcBatchDecoder {
    let decoder = LdpcBatchDecoder::with_selectors(
        code.clone(),
        config(NORMALIZATION, true),
        cap,
        DecodedWord::Codeword,
        route_selectors(route),
    );
    match route {
        BatchRoute::Lane(gf2_coding::ldpc::LaneBackend::Portable) => decoder.with_portable_lanes(),
        _ => decoder,
    }
}

fn lane_routes() -> impl Iterator<Item = BatchRoute> {
    ldpc_lane_backends().into_iter().map(BatchRoute::Lane)
}

struct Decoded {
    words: Vec<BitVec>,
    outcomes: Vec<DecodeOutcome>,
    posteriors: Vec<u32>,
}

fn decode(decoder: &mut LdpcBatchDecoder, frames: &[Vec<Llr>]) -> Decoded {
    let views: Vec<&[Llr]> = frames.iter().map(Vec::as_slice).collect();
    let n = frames[0].len();
    let mut words = vec![BitVec::new(); frames.len()];
    let mut outcomes = vec![DecodeOutcome::default(); frames.len()];
    let mut posteriors = vec![Llr::zero(); frames.len() * n];
    decoder.decode_batch_with_posteriors(&views, &mut words, &mut outcomes, &mut posteriors);
    Decoded {
        words,
        outcomes,
        posteriors: posteriors.iter().map(|llr| llr.value().to_bits()).collect(),
    }
}

#[test]
fn one_late_frame_holds_seven_terminated_lanes() {
    let code = ldpc_batch_code();
    let mut single = LdpcDecoder::with_config(code.clone(), config(NORMALIZATION, true));
    let late = ldpc_batch_frames()
        .into_iter()
        .find(|frame| {
            let result = single.decode_to_codeword(frame, LDPC_BATCH_CAP);
            result.converged && result.iterations >= 3
        })
        .expect("the suite holds a late converging frame");
    let late_iterations = single.decode_to_codeword(&late, LDPC_BATCH_CAP).iterations;
    // The all-zero codeword at a clean channel satisfies every check after
    // the first iteration.
    let clean = vec![Llr::new(8.0); code.n()];
    let mut frames = vec![clean; LANES - 1];
    frames.insert(LANES / 2, late);

    for route in lane_routes() {
        let mut decoder = lane_decoder(&code, route, LDPC_BATCH_CAP);
        let decoded = decode(&mut decoder, &frames);
        let iterations: Vec<usize> = decoded.outcomes.iter().map(|o| o.iterations).collect();
        let mut expected = vec![1; LANES];
        expected[LANES / 2] = late_iterations;
        assert_eq!(iterations, expected, "{route:?}");
        for (frame, outcome) in frames.iter().zip(&decoded.outcomes) {
            let reference = single.decode_to_codeword(frame, LDPC_BATCH_CAP);
            assert_eq!(outcome.iterations, reference.iterations);
            assert_eq!(outcome.converged, reference.converged);
        }

        let counts = WaveCounts::of(&iterations);
        assert_eq!(counts.wave_iterations, late_iterations);
        assert_eq!(
            counts.terminated_lane_iterations,
            (LANES - 1) * (late_iterations - 1)
        );
        assert_eq!(counts.idle_lane_iterations, 0);
    }
}

#[test]
fn the_sorted_arm_leaves_every_frame_result_unchanged() {
    let code = ldpc_batch_code();
    let frames = ldpc_batch_frames();
    let n = code.n();
    for route in lane_routes() {
        let mut decoder = lane_decoder(&code, route, LDPC_BATCH_CAP);
        let in_order = decode(&mut decoder, &frames);
        let iterations: Vec<usize> = in_order.outcomes.iter().map(|o| o.iterations).collect();
        let order = iteration_order(&iterations);
        let sorted_frames: Vec<Vec<Llr>> = order.iter().map(|&f| frames[f].clone()).collect();
        let sorted = decode(&mut decoder, &sorted_frames);
        for (position, &frame) in order.iter().enumerate() {
            assert_eq!(sorted.words[position], in_order.words[frame], "{route:?}");
            assert_eq!(sorted.outcomes[position], in_order.outcomes[frame]);
            assert_eq!(
                sorted.posteriors[position * n..(position + 1) * n],
                in_order.posteriors[frame * n..(frame + 1) * n]
            );
        }
        assert!(
            WaveCounts::of(&order.iter().map(|&f| iterations[f]).collect::<Vec<_>>())
                .wave_iterations
                <= WaveCounts::of(&iterations).wave_iterations
        );

        let llrs: Vec<f32> = frames.iter().flatten().map(|llr| llr.value()).collect();
        let arms = ArmSet::prepare(&code, llrs, route, LDPC_BATCH_CAP, NORMALIZATION).unwrap();
        assert_eq!(arms.iterations, iterations);
        assert_eq!(arms.order, order);
    }
}

#[test]
fn the_arm_decoder_satisfies_the_shared_batch_contract() {
    let code = ldpc_batch_code();
    let mut single = LdpcDecoder::with_config(code.clone(), config(NORMALIZATION, true));
    for route in lane_routes() {
        batch_soft_decoder_contract(
            &mut lane_decoder(&code, route, LDPC_BATCH_CAP),
            |llrs| single.decode_to_codeword(llrs, LDPC_BATCH_CAP),
            &ldpc_batch_frames(),
            ConvergenceMix::EarlyLateAndNonConverging,
        );
    }
}

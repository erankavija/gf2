//! The batch soft-decoder contract over each soft decoder of the crate:
//! through the per-frame path every `SoftDecoder` has, and through
//! `IterativeBatchDecoder` for the iterative ones.

use gf2_coding::channel::AwgnChannel;
use gf2_coding::gldpc::{self, GldpcDecoder, QcGldpcCode};
use gf2_coding::grand::{OrbGrand, OrbGrandConfig};
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::nr_5g::{
    Nr5gRateMatchedBatchDecoder, Nr5gRateMatchedCode, Nr5gRateMatchedDecoder,
};
use gf2_coding::ldpc::{
    DecoderAlgorithm, DecoderConfig, LdpcBatchDecoder, LdpcDecoder, LdpcEncoder, QuasiCyclicLdpc,
    SOFT_DECODE_MAX_ITERATIONS,
};
use gf2_coding::linear::LinearBlockCode;
use gf2_coding::llr::Llr;
use gf2_coding::osd::{GeneratorMatrixOsdDecoder, OsdConfig};
use gf2_coding::product::{
    ChasePyndiahConfig, ChasePyndiahDecoder, ComponentEngine, ExtendedBchComponent, ProductCode,
    TurboDecoder, TurboDecoderConfig,
};
use gf2_coding::test_support::{bpsk_awgn_llrs, generic_ebch_16_11, ldpc_batch_code};
use gf2_coding::traits::block::ParityCheckMatrixAccess;
use gf2_coding::traits::block::{BinaryBlockCode, BlockCode, BlockEncoder};
use gf2_coding::traits::conformance::{batch_soft_decoder_contract, ConvergenceMix};
use gf2_coding::traits::{
    BatchSoftDecoder, DecodeIntoResult, DecoderResult, IterativeBatchDecoder, IterativeSoftDecoder,
    SoftDecoder,
};
use gf2_core::BitVec;
use rand::rngs::StdRng;
use rand::SeedableRng;

const SEED: u64 = 0x2438_c16f;

/// `count` random codewords of `encoder`.
fn random_codewords(encoder: &(impl BinaryBlockCode + BlockEncoder), count: usize) -> Vec<BitVec> {
    let mut rng = StdRng::seed_from_u64(SEED);
    (0..count)
        .map(|_| {
            encoder
                .encode(&BitVec::random(encoder.k(), &mut rng))
                .unwrap()
        })
        .collect()
}

fn noiseless_frame(codeword: &BitVec) -> Vec<Llr> {
    (0..codeword.len())
        .map(|i| Llr::new(if codeword.get(i) { -1.0 } else { 1.0 }))
        .collect()
}

/// Each codeword observed through AWGN of the standard deviation at its
/// index in `sigmas`.
fn noisy_frames(codewords: &[BitVec], sigmas: &[f64]) -> Vec<Vec<Llr>> {
    let mut rng = StdRng::seed_from_u64(SEED);
    codewords
        .iter()
        .zip(sigmas)
        .map(|(codeword, &sigma)| {
            let channel = AwgnChannel::from_variance(sigma * sigma);
            bpsk_awgn_llrs(codeword, &channel, &mut rng)
        })
        .collect()
}

/// One noisy frame per entry of [`SIGMAS`], each of another codeword.
fn frame_set(encoder: &(impl BinaryBlockCode + BlockEncoder)) -> Vec<Vec<Llr>> {
    noisy_frames(&random_codewords(encoder, SIGMAS.len()), &SIGMAS)
}

/// Asserts the contract of the per-frame path of `decoder`, with `reference`
/// an equally built decoder.
fn assert_default_path<D: SoftDecoder>(mut decoder: D, reference: D, frames: &[Vec<Llr>]) {
    batch_soft_decoder_contract(
        &mut decoder,
        |llrs| reference.decode_soft_with_result(llrs),
        frames,
        ConvergenceMix::Any,
    );
}

/// Asserts the contract of the adapter over `decoder` at `cap`, with
/// `reference` an equally built decoder, on a frame set mixing early, late
/// and non-converging frames.
fn assert_adapter<D: IterativeSoftDecoder>(
    decoder: D,
    mut reference: D,
    cap: usize,
    frames: &[Vec<Llr>],
) {
    batch_soft_decoder_contract(
        &mut IterativeBatchDecoder::new(decoder, cap),
        |llrs| reference.decode_iterative(llrs, cap),
        frames,
        ConvergenceMix::EarlyLateAndNonConverging,
    );
}

/// Noise deviations from clean to undecodable, interleaved so that frames of
/// each kind are neighbours.
const SIGMAS: [f64; 12] = [
    0.45, 0.9, 1.6, 0.8, 0.5, 1.4, 0.85, 0.95, 0.4, 1.8, 0.75, 1.0,
];

const CAP: usize = 20;

fn gldpc_code() -> QcGldpcCode {
    QcGldpcCode::lentmaier(7, 4, 1).unwrap()
}

fn nr_code() -> Nr5gRateMatchedCode {
    QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 49).unwrap()
}

#[test]
fn osd_default_path_satisfies_the_batch_contract() {
    let code = LinearBlockCode::hamming(4);
    let decoder = || GeneratorMatrixOsdDecoder::new(code.clone(), OsdConfig::new(1)).unwrap();
    assert_default_path(decoder(), decoder(), &frame_set(&code));
}

#[test]
fn orbgrand_default_path_satisfies_the_batch_contract() {
    let code = generic_ebch_16_11();
    let decoder = || {
        let config = OrbGrandConfig {
            max_queries: 6,
            ..OrbGrandConfig::default()
        };
        OrbGrand::with_config(&code.parity_check_matrix().unwrap(), config)
    };
    let frames = frame_set(&code);
    // The query budget separates found codewords from exhausted searches.
    let found = |llrs: &Vec<Llr>| decoder().decode_soft_with_result(llrs).converged;
    assert!(frames.iter().any(found) && !frames.iter().all(found));
    assert_default_path(decoder(), decoder(), &frames);
}

#[test]
fn ldpc_default_path_satisfies_the_batch_contract() {
    let frames = frame_set(&LdpcEncoder::new(ldpc_batch_code()).unwrap());
    let decoder = || LdpcDecoder::new(ldpc_batch_code());
    assert_default_path(decoder(), decoder(), &frames);
}

#[test]
fn gldpc_default_path_satisfies_the_batch_contract() {
    let frames = frame_set(&gldpc_code());
    let decoder = || GldpcDecoder::new(gldpc_code());
    assert_default_path(decoder(), decoder(), &frames);
}

#[test]
fn rate_matched_nr_default_path_satisfies_the_batch_contract() {
    let code = nr_code();
    let frames = frame_set(&code);
    assert_default_path(code.clone(), code.clone(), &frames);
    let decoder = || Nr5gRateMatchedDecoder::new(code.clone());
    assert_default_path(decoder(), decoder(), &frames);
}

/// Turbo decoders of the square of eBCH(16,11): SOGRAND, whose few queries
/// leave some frames undecoded, and BCJR.
fn turbo_decoders() -> [TurboDecoder<ExtendedBchComponent>; 2] {
    let limits = TurboDecoderConfig {
        max_iterations: 3,
        max_queries: 50,
        ..TurboDecoderConfig::default()
    };
    let bcjr = TurboDecoderConfig {
        engine: ComponentEngine::Bcjr,
        ..limits.clone()
    };
    [limits, bcjr].map(|config| {
        TurboDecoder::with_config(ExtendedBchComponent::ebch_16_11(), config).unwrap()
    })
}

fn chase_pyndiah_decoder() -> ChasePyndiahDecoder<ExtendedBchComponent> {
    ChasePyndiahDecoder::new(ExtendedBchComponent::ebch_16_11()).unwrap()
}

fn product_code() -> ProductCode<ExtendedBchComponent> {
    ProductCode::new(ExtendedBchComponent::ebch_16_11())
}

/// Asserts the batch contract of `decoder` on frames of which some converge.
fn assert_product_default_path<D: SoftDecoder>(decoder: D, reference: D) {
    let code = product_code();
    assert_eq!((decoder.k(), decoder.n()), (code.k(), code.n()));
    assert_eq!(decoder.soft_decoded_len(), code.k());
    let frames = frame_set(&code);
    let converged = |llrs: &Vec<Llr>| reference.decode_soft_with_result(llrs).converged;
    assert!(frames.iter().any(converged) && !frames.iter().all(converged));
    assert_default_path(decoder, reference, &frames);
}

#[test]
fn product_decoder_default_paths_satisfy_the_batch_contract() {
    for (decoder, reference) in turbo_decoders().into_iter().zip(turbo_decoders()) {
        assert_product_default_path(decoder, reference);
    }
    assert_product_default_path(chase_pyndiah_decoder(), chase_pyndiah_decoder());
}

#[test]
fn turbo_decoder_reports_the_queries_its_engine_counts() {
    let frame = frame_set(&product_code()).swap_remove(0);
    let [sogrand, bcjr] = turbo_decoders();
    let queries = |decoder: &TurboDecoder<_>| decoder.decode_soft_with_result(&frame).queries;
    let counted = queries(&sogrand);
    assert!(counted > Some(0));
    assert_eq!(counted, sogrand.decode(&frame).total_queries);
    assert_eq!(queries(&bcjr), None);
    let chase = chase_pyndiah_decoder();
    assert_eq!(chase.decode_soft_with_result(&frame).queries, None);
    for result in [bcjr.decode(&frame), chase.decode(&frame)] {
        assert_eq!(result.total_queries, None);
        assert_eq!(result.queries_per_bit, None);
        assert_eq!(DecoderResult::from(result).queries, None);
    }
}

/// Without a codeword test per half-iteration the iterations run out on a
/// product codeword, and with none the channel decides.
#[test]
fn product_decoders_report_a_valid_word_after_their_last_iteration() {
    let code = product_code();
    let codeword = random_codewords(&code, 1).swap_remove(0);
    let clean = noiseless_frame(&codeword);
    let mut erroneous = clean.clone();
    erroneous[0] = Llr::new(-erroneous[0].value());

    let every_iteration = TurboDecoderConfig {
        max_iterations: 2,
        no_early_termination: true,
        engine: ComponentEngine::Bcjr,
        ..TurboDecoderConfig::default()
    };
    let no_iteration = TurboDecoderConfig {
        max_iterations: 0,
        ..TurboDecoderConfig::default()
    };
    let turbo =
        |config| TurboDecoder::with_config(ExtendedBchComponent::ebch_16_11(), config).unwrap();
    let chase = ChasePyndiahDecoder::with_config(
        ExtendedBchComponent::ebch_16_11(),
        ChasePyndiahConfig {
            max_iterations: 0,
            ..ChasePyndiahConfig::default()
        },
    )
    .unwrap();
    let check = |decoder: &dyn SoftDecoder, llrs: &[Llr], iterations, valid| {
        let result = decoder.decode_soft_with_result(llrs);
        assert_eq!(result.iterations, iterations);
        assert_eq!(
            (result.converged, result.syndrome_check_passed),
            (valid, valid)
        );
    };
    check(&turbo(every_iteration), &clean, 2, true);
    for decoder in [&turbo(no_iteration) as &dyn SoftDecoder, &chase] {
        check(decoder, &clean, 0, true);
        check(decoder, &erroneous, 0, false);
    }
}

/// The documented panic of the [`SoftDecoder`] contract, in every implementer.
#[test]
fn every_soft_decoder_panics_on_a_wrong_llr_length() {
    let hamming = LinearBlockCode::hamming(4);
    let [sogrand, bcjr] = turbo_decoders();
    let decoders: [(&str, Box<dyn SoftDecoder>); 9] = [
        ("LDPC", Box::new(LdpcDecoder::new(ldpc_batch_code()))),
        ("GLDPC", Box::new(GldpcDecoder::new(gldpc_code()))),
        ("rate-matched code", Box::new(nr_code())),
        (
            "rate-matched decoder",
            Box::new(Nr5gRateMatchedDecoder::new(nr_code())),
        ),
        (
            "ORBGRAND",
            Box::new(OrbGrand::new(&hamming.parity_check_matrix().unwrap())),
        ),
        (
            "OSD",
            Box::new(GeneratorMatrixOsdDecoder::new(hamming, OsdConfig::new(1)).unwrap()),
        ),
        ("turbo SOGRAND", Box::new(sogrand)),
        ("turbo BCJR", Box::new(bcjr)),
        ("Chase-Pyndiah", Box::new(chase_pyndiah_decoder())),
    ];
    for (name, decoder) in &decoders {
        for length in [decoder.n() - 1, decoder.n() + 1] {
            let llrs = vec![Llr::new(1.0); length];
            let panics = |decode: &dyn Fn()| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).is_err()
            };
            assert!(
                panics(&|| drop(decoder.decode_soft(&llrs)))
                    && panics(&|| drop(decoder.decode_soft_with_result(&llrs))),
                "{name} at {length} LLRs"
            );
        }
    }
}

/// Asserts that the per-frame path of `decoder` reports the word and metadata
/// of `reference` at `cap`, over the frames of `encoder` at one converging and
/// one capped noise deviation.
fn assert_default_outcome_is_the_iterative_result<D: SoftDecoder>(
    encoder: &(impl BinaryBlockCode + BlockEncoder),
    mut decoder: D,
    mut reference: impl FnMut(&[Llr], usize) -> DecoderResult,
    cap: usize,
) {
    let codewords = random_codewords(encoder, 2);
    let frames = noisy_frames(&codewords, &[0.5, 3.0]);
    let mut verdicts = Vec::new();
    for frame in &frames {
        let expected = reference(frame, cap);
        let result = decoder.decode_soft_with_result(frame);
        assert_eq!(result, expected);
        assert_eq!(decoder.decode_soft(frame), expected.decoded_bits);
        let (word, outcome) = decode_one(&mut decoder, frame);
        assert_eq!(word, expected.decoded_bits);
        assert_eq!(outcome, expected.outcome());
        if !expected.converged {
            assert_eq!(expected.iterations, cap);
        }
        verdicts.push(expected.converged);
    }
    assert_eq!(verdicts, [true, false]);
}

#[test]
fn rate_matched_nr_code_default_path_outcome_is_the_iterative_result() {
    let code = nr_code();
    assert_default_outcome_is_the_iterative_result(
        &code,
        code.clone(),
        |llrs, cap| Nr5gRateMatchedDecoder::new(code.clone()).decode_iterative(llrs, cap),
        SOFT_DECODE_MAX_ITERATIONS,
    );
}

#[test]
fn rate_matched_nr_decoder_default_path_outcome_is_the_iterative_result() {
    let code = nr_code();
    for algorithm in [
        DecoderAlgorithm::MinSum,
        DecoderAlgorithm::NormalizedMinSum(0.55),
        DecoderAlgorithm::OffsetMinSum(0.5),
        DecoderAlgorithm::SumProduct,
    ] {
        let decoder = || {
            Nr5gRateMatchedDecoder::with_config(code.clone(), DecoderConfig::new(algorithm, true))
        };
        assert_default_outcome_is_the_iterative_result(
            &code,
            decoder(),
            |llrs, cap| decoder().decode_iterative(llrs, cap),
            SOFT_DECODE_MAX_ITERATIONS,
        );
    }
    let decoder = || {
        Nr5gRateMatchedDecoder::with_config(
            code.clone(),
            DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.6), true),
        )
    };
    let mut used = decoder();
    used.decode_iterative(
        &noiseless_frame(&code.encode(&BitVec::zeros(code.k())).unwrap()),
        1,
    );
    let frame = frame_set(&code).pop().unwrap();
    assert_eq!(
        used.decode_soft_with_result(&frame),
        decoder().decode_soft_with_result(&frame)
    );
    assert_eq!(used.last_iteration_count(), 1);
    assert_default_outcome_is_the_iterative_result(
        &code,
        used,
        |llrs, cap| decoder().decode_iterative(llrs, cap),
        SOFT_DECODE_MAX_ITERATIONS,
    );
}

#[test]
fn gldpc_default_path_outcome_is_the_iterative_result() {
    let decoder = || GldpcDecoder::new(gldpc_code());
    assert_default_outcome_is_the_iterative_result(
        &gldpc_code(),
        decoder(),
        |llrs, cap| decoder().decode_iterative(llrs, cap),
        gldpc::SOFT_DECODE_MAX_ITERATIONS,
    );
}

#[test]
fn ldpc_default_path_outcome_is_the_iterative_codeword_result() {
    let code = ldpc_batch_code();
    let encoder = LdpcEncoder::new(code.clone()).unwrap();
    for algorithm in [
        DecoderAlgorithm::MinSum,
        DecoderAlgorithm::NormalizedMinSum(0.55),
        DecoderAlgorithm::OffsetMinSum(0.5),
        DecoderAlgorithm::SumProduct,
    ] {
        for early_termination in [true, false] {
            let config = DecoderConfig::new(algorithm, early_termination);
            assert_default_outcome_is_the_iterative_result(
                &encoder,
                LdpcDecoder::with_config(code.clone(), config),
                |llrs, cap| {
                    let expected = LdpcDecoder::with_config(code.clone(), config)
                        .decode_to_codeword(llrs, cap);
                    assert_eq!(
                        expected.converged,
                        code.is_valid_codeword(&expected.decoded_bits)
                    );
                    expected
                },
                SOFT_DECODE_MAX_ITERATIONS,
            );
        }
    }
}

#[test]
fn ldpc_shared_reference_decode_preserves_the_last_mutable_decode() {
    let code = ldpc_batch_code();
    let frames = frame_set(&LdpcEncoder::new(code.clone()).unwrap());
    let mut decoder = LdpcDecoder::new(code);
    decoder.decode_to_codeword(&frames[0], 1);
    let posterior = decoder.posterior_llrs().to_vec();
    let expected = LdpcDecoder::new(ldpc_batch_code()).decode_soft_with_result(&frames[1]);
    assert_eq!(decoder.decode_soft_with_result(&frames[1]), expected);
    assert_eq!(decoder.posterior_llrs(), posterior);
    assert_eq!(decoder.last_iteration_count(), 1);
}

/// The batch decoders' `new` decodes as the single-frame decoders' `new` does.
#[test]
fn default_batch_decoders_decode_as_the_default_single_frame_decoders() {
    // Two noisy words per deviation cover the waves of both decoders.
    let sigmas = SIGMAS.repeat(2);
    let code = ldpc_batch_code();
    let encoder = LdpcEncoder::new(code.clone()).unwrap();
    let frames = noisy_frames(&random_codewords(&encoder, sigmas.len()), &sigmas);
    let single = LdpcDecoder::new(code.clone());
    batch_soft_decoder_contract(
        &mut LdpcBatchDecoder::new(code),
        |llrs| single.decode_soft_with_result(llrs),
        &frames,
        ConvergenceMix::Any,
    );

    let code = nr_code();
    let frames = noisy_frames(&random_codewords(&code, sigmas.len()), &sigmas);
    let single = Nr5gRateMatchedDecoder::new(code.clone());
    batch_soft_decoder_contract(
        &mut Nr5gRateMatchedBatchDecoder::new(code),
        |llrs| single.decode_soft_with_result(llrs),
        &frames,
        ConvergenceMix::Any,
    );
}

/// Both soft entry points decode the transmitted word on a correctable noisy
/// frame, agree on every frame, and report successful decoding consistently.
fn assert_decode_soft_decodes<D: SoftDecoder>(
    encoder: &(impl BinaryBlockCode + BlockEncoder),
    decoder: impl Fn() -> D,
    hard_output: impl Fn(&[Llr]) -> BitVec,
) {
    let mut rng = StdRng::seed_from_u64(SEED);
    let messages: Vec<_> = (0..SIGMAS.len())
        .map(|_| BitVec::random(encoder.k(), &mut rng))
        .collect();
    let codewords: Vec<_> = messages
        .iter()
        .map(|message| encoder.encode(message).unwrap())
        .collect();
    let mut corrected = 0;
    for ((frame, codeword), message) in noisy_frames(&codewords, &SIGMAS)
        .iter()
        .zip(&codewords)
        .zip(&messages)
    {
        let mut decoder = decoder();
        let sent = if decoder.soft_decoded_len() == encoder.n() {
            codeword
        } else {
            message
        };
        assert_eq!(decoder.decode_soft(&noiseless_frame(codeword)), *sent);
        let word = decoder.decode_soft(frame);
        let result = decoder.decode_soft_with_result(frame);
        assert_eq!(word, result.decoded_bits);
        assert_eq!(word.len(), decoder.soft_decoded_len());
        assert!(result.iterations > 0);
        assert_eq!(result.converged, result.syndrome_check_passed);
        let (batched, outcome) = decode_one(&mut decoder, frame);
        assert_eq!(batched, word);
        assert_eq!(outcome, result.outcome());
        if word == *sent {
            assert!(result.converged && result.syndrome_check_passed);
            if hard_output(frame) != *sent {
                corrected += 1;
            }
        }
    }
    assert!(
        corrected > 0,
        "a noisy frame must be corrected, not just hard-decided"
    );
}

#[test]
fn ldpc_decode_soft_corrects_a_frame_its_hard_decision_gets_wrong() {
    let code = ldpc_batch_code();
    let positions: Vec<_> = (0..code.n()).collect();
    assert_decode_soft_decodes(
        &LdpcEncoder::new(code.clone()).unwrap(),
        || LdpcDecoder::new(code.clone()),
        |frame| hard_decisions(frame, &positions),
    );
}

#[test]
fn gldpc_decode_soft_corrects_a_frame_its_hard_decision_gets_wrong() {
    let code = gldpc_code();
    assert_decode_soft_decodes(
        &code,
        || GldpcDecoder::new(code.clone()),
        |frame| hard_decisions(frame, code.systematic_positions()),
    );
}

#[test]
fn rate_matched_nr_soft_entry_points_correct_a_frame_their_hard_decision_gets_wrong() {
    let code = nr_code();
    let decoder = || Nr5gRateMatchedDecoder::new(code.clone());
    let hard = |frame: &[Llr]| decoder().decode_iterative(frame, 0).decoded_bits;
    assert_decode_soft_decodes(&code, || code.clone(), hard);
    assert_decode_soft_decodes(&code, decoder, hard);
}

#[test]
fn osd_decode_soft_corrects_a_frame_its_hard_decision_gets_wrong() {
    let code = LinearBlockCode::hamming(4);
    let positions: Vec<_> = (0..code.n()).collect();
    assert_decode_soft_decodes(
        &code,
        || GeneratorMatrixOsdDecoder::new(code.clone(), OsdConfig::new(1)).unwrap(),
        |frame| code.project_message(&hard_decisions(frame, &positions)),
    );
}

#[test]
fn orbgrand_decode_soft_corrects_a_frame_its_hard_decision_gets_wrong() {
    let code = generic_ebch_16_11();
    let positions: Vec<_> = (0..code.k()).collect();
    assert_decode_soft_decodes(
        &code,
        || OrbGrand::new(&code.parity_check_matrix().unwrap()),
        |frame| hard_decisions(frame, &positions),
    );
}

#[test]
fn product_decoders_correct_a_frame_their_hard_decision_gets_wrong() {
    let code = product_code();
    let (n, k) = (code.component().n(), code.component().k());
    let positions: Vec<_> = (0..k * k).map(|bit| bit / k * n + bit % k).collect();
    let hard = |frame: &[Llr]| hard_decisions(frame, &positions);
    for engine in 0..2 {
        let decoder = || turbo_decoders().into_iter().nth(engine).unwrap();
        assert_decode_soft_decodes(&code, decoder, hard);
    }
    assert_decode_soft_decodes(&code, chase_pyndiah_decoder, hard);
}

#[test]
fn ldpc_adapter_satisfies_the_batch_contract() {
    let frames = frame_set(&LdpcEncoder::new(ldpc_batch_code()).unwrap());
    let decoder = || LdpcDecoder::new(ldpc_batch_code());
    assert_adapter(decoder(), decoder(), CAP, &frames);
}

#[test]
fn gldpc_adapter_satisfies_the_batch_contract() {
    let frames = frame_set(&gldpc_code());
    let decoder = || GldpcDecoder::new(gldpc_code());
    assert_adapter(decoder(), decoder(), CAP, &frames);
}

#[test]
fn rate_matched_nr_adapter_satisfies_the_batch_contract() {
    let code = nr_code();
    let frames = frame_set(&code);
    let decoder = || Nr5gRateMatchedDecoder::new(code.clone());
    assert_adapter(decoder(), decoder(), CAP, &frames);
}

fn decode_one<D: BatchSoftDecoder>(decoder: &mut D, frame: &[Llr]) -> (BitVec, DecodeIntoResult) {
    let mut decoded = [BitVec::new()];
    let mut outcomes = [DecodeIntoResult::default()];
    decoder.decode_batch(&[frame], &mut decoded, &mut outcomes);
    let [word] = decoded;
    (word, outcomes[0])
}

fn hard_decisions(frame: &[Llr], positions: &[usize]) -> BitVec {
    let mut bits = BitVec::with_capacity(positions.len());
    for &position in positions {
        bits.push_bit(frame[position].hard_decision());
    }
    bits
}

#[test]
fn trait_object_worker_context_defaults_to_the_same_decode() {
    let frames = frame_set(&LdpcEncoder::new(ldpc_batch_code()).unwrap());
    let views: Vec<_> = frames.iter().map(Vec::as_slice).collect();
    let mut decoder = IterativeBatchDecoder::new(LdpcDecoder::new(ldpc_batch_code()), CAP);
    let mut expected = vec![BitVec::new(); frames.len()];
    let mut expected_outcomes = vec![DecodeIntoResult::default(); frames.len()];
    decoder.decode_batch(&views, &mut expected, &mut expected_outcomes);
    let decoder: &mut dyn BatchSoftDecoder = &mut decoder;
    for workers in [1, 6, 24] {
        let mut decoded = vec![BitVec::new(); frames.len()];
        let mut outcomes = vec![DecodeIntoResult::default(); frames.len()];
        decoder.decode_batch_with_workers(
            &views,
            &mut decoded,
            &mut outcomes,
            std::num::NonZeroUsize::new(workers).unwrap(),
        );
        assert_eq!(decoded, expected);
        assert_eq!(outcomes, expected_outcomes);
    }
}

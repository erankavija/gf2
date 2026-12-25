//! Rate-matched 5G NR implementer of [`BatchSoftDecoder`]: each frame is
//! prepared onto the mother code and a batch decodes through
//! [`LdpcBatchDecoder`].

use super::{default_config, Nr5gRateMatchedCode};
use crate::ldpc::{BatchRoute, DecoderConfig, LdpcBatchDecoder};
use crate::llr::Llr;
use crate::traits::{BatchSoftDecoder, DecodeIntoResult};
use crate::tuning::{self, DecodeSelectors};
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::LANES;
use std::num::NonZeroUsize;

/// Batch decoder of one rate-matched 5G NR LDPC code under one configuration
/// and iteration cap.
///
/// A frame is the `target_n` LLRs of one transmitted word. Each frame is
/// prepared onto the mother code as [`Nr5gRateMatchedCode::prepare_llrs`]
/// prepares it, under the rate matching of `@/citation/ThreeGpp2017`: the
/// received LLR at a transmitted position, the zero LLR at a punctured
/// systematic or truncated parity position and
/// [`FILLER_LLR`](super::FILLER_LLR) at a filler position. The prepared frames
/// decode on the mother code in the waves of an [`LdpcBatchDecoder`], which
/// gives each wave its lane or single-frame route, and the decoded word of a
/// frame is its `target_k` message bits.
///
/// A frame's decoded word and outcome equal those of `decode_iterative` on a
/// [`Nr5gRateMatchedDecoder`](super::Nr5gRateMatchedDecoder) of the same
/// configuration, on the same LLRs and cap, for every batch size, position and route, under the
/// batch clauses of `docs/reference/ldpc-decoder-numerical-contract.md`.
///
/// The decoder owns the prepared LLRs and mother codewords of one wave beside
/// the workspace of the inner decoder. After a first decode, a decode into
/// words that already hold [`decoded_len`](BatchSoftDecoder::decoded_len)
/// bits of storage allocates nothing.
///
/// # Examples
///
/// ```
/// use gf2_coding::ldpc::nr_5g::NrBaseGraph;
/// use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedBatchDecoder;
/// use gf2_coding::ldpc::QuasiCyclicLdpc;
/// use gf2_coding::llr::Llr;
/// use gf2_coding::traits::block::BlockEncoder;
/// use gf2_coding::traits::{BatchSoftDecoder, DecodeIntoResult};
/// use gf2_core::BitVec;
///
/// let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 49).unwrap();
/// let messages: Vec<BitVec> = (0..11)
///     .map(|seed| BitVec::random_seeded(code.k(), seed))
///     .collect();
/// let frames: Vec<Vec<Llr>> = messages
///     .iter()
///     .map(|message| {
///         let sent = code.encode(message).unwrap();
///         (0..sent.len())
///             .map(|i| Llr::new(if sent.get(i) { -4.0 } else { 4.0 }))
///             .collect()
///     })
///     .collect();
///
/// let mut decoder = Nr5gRateMatchedBatchDecoder::new(code);
/// assert_eq!((decoder.frame_len(), decoder.decoded_len()), (256, 49));
///
/// let views: Vec<&[Llr]> = frames.iter().map(Vec::as_slice).collect();
/// let mut decoded = vec![BitVec::new(); views.len()];
/// let mut outcomes = vec![DecodeIntoResult::default(); views.len()];
/// decoder.decode_batch(&views, &mut decoded, &mut outcomes);
///
/// assert_eq!(decoded, messages);
/// assert!(outcomes.iter().all(|outcome| outcome.converged));
/// ```
pub struct Nr5gRateMatchedBatchDecoder {
    rm_code: Nr5gRateMatchedCode,
    inner: LdpcBatchDecoder,
    /// Mother-code LLRs of one wave, frame after frame.
    prepared: Vec<Llr>,
    /// Mother codewords of one wave.
    codewords: Vec<BitVec>,
}

impl std::fmt::Debug for Nr5gRateMatchedBatchDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nr5gRateMatchedBatchDecoder")
            .field("rm_code", &self.rm_code)
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Nr5gRateMatchedBatchDecoder {
    /// Builds the batch counterpart of
    /// [`Nr5gRateMatchedDecoder::new`](super::Nr5gRateMatchedDecoder::new), with
    /// the iteration cap [`SOFT_DECODE_MAX_ITERATIONS`](super::SOFT_DECODE_MAX_ITERATIONS).
    ///
    /// # Panics
    ///
    /// As [`Self::with_config`].
    #[must_use]
    pub fn new(rm_code: Nr5gRateMatchedCode) -> Self {
        Self::with_config(rm_code, default_config())
    }

    /// Builds the decoder under `config`, with the decode selectors of the
    /// process-wide coding tuning section ([`tuning::active`]), read once here.
    ///
    /// # Panics
    ///
    /// As [`Self::with_selectors`], and as [`tuning::active`].
    #[must_use]
    pub fn with_config(rm_code: Nr5gRateMatchedCode, config: DecoderConfig) -> Self {
        let selectors = tuning::active().section.decode().clone();
        Self::with_selectors(rm_code, config, selectors)
    }

    /// Builds the decoder under `config` with the given decode selectors.
    ///
    /// The builder selects a route for equivalence tests and benchmarks; decoded
    /// results and per-frame outcomes are identical on every route
    /// (`docs/reference/ldpc-decoder-numerical-contract.md`).
    ///
    /// The iteration cap is [`SOFT_DECODE_MAX_ITERATIONS`](super::SOFT_DECODE_MAX_ITERATIONS) until
    /// [`Self::with_max_iterations`] sets another. Construction allocates the
    /// inner decoder of the mother code and the buffers of one wave.
    ///
    /// # Panics
    ///
    /// Panics as [`LdpcBatchDecoder::with_selectors`].
    #[must_use]
    pub fn with_selectors(
        rm_code: Nr5gRateMatchedCode,
        config: DecoderConfig,
        selectors: DecodeSelectors,
    ) -> Self {
        let inner =
            LdpcBatchDecoder::with_selectors(rm_code.mother_code().clone(), config, selectors);
        let full_n = rm_code.params().full_n;
        Self {
            inner,
            prepared: vec![Llr::zero(); LANES * full_n],
            codewords: vec![BitVec::with_capacity(full_n); LANES],
            rm_code,
        }
    }

    /// Sets the iteration cap of every frame; a cap of zero behaves as in
    /// [`Nr5gRateMatchedDecoder`](super::Nr5gRateMatchedDecoder)'s
    /// `decode_iterative`.
    #[must_use]
    pub fn with_max_iterations(mut self, max_iterations: usize) -> Self {
        self.inner = self.inner.with_max_iterations(max_iterations);
        self
    }

    /// The rate-matched code.
    #[must_use]
    pub fn code(&self) -> &Nr5gRateMatchedCode {
        &self.rm_code
    }

    /// The iteration cap of every frame.
    #[must_use]
    pub fn max_iterations(&self) -> usize {
        self.inner.max_iterations()
    }

    /// The decode selectors the routes are decided from.
    #[must_use]
    pub fn selectors(&self) -> &DecodeSelectors {
        self.inner.selectors()
    }

    /// Holds the lane route on the portable backend, as
    /// [`LdpcBatchDecoder::with_portable_lanes`] does.
    ///
    /// The builder selects a route for equivalence tests and benchmarks; decoded
    /// results and per-frame outcomes are identical on every route
    /// (`docs/reference/ldpc-decoder-numerical-contract.md`).
    #[must_use]
    pub fn with_portable_lanes(mut self) -> Self {
        self.inner = self.inner.with_portable_lanes();
        self
    }

    /// The route of a wave of `frames` frames on the mother code, as
    /// [`LdpcBatchDecoder::batch_route`] gives it.
    #[must_use]
    pub fn batch_route(&self, frames: usize) -> BatchRoute {
        self.inner.batch_route(frames)
    }

    /// The mother-code wave route under configured concurrent decode `workers`.
    #[must_use]
    pub fn batch_route_with_workers(&self, frames: usize, workers: NonZeroUsize) -> BatchRoute {
        self.inner.batch_route_with_workers(frames, workers)
    }
}

impl BatchSoftDecoder for Nr5gRateMatchedBatchDecoder {
    /// `target_n`, the transmitted bits of one frame.
    fn frame_len(&self) -> usize {
        self.rm_code.n()
    }

    /// `target_k`, the message bits of one frame.
    fn decoded_len(&self) -> usize {
        self.rm_code.k()
    }

    /// The granularity of [`LdpcBatchDecoder`].
    fn batch_granularity(&self) -> usize {
        self.inner.batch_granularity()
    }

    /// # Panics
    ///
    /// Panics as [`BatchSoftDecoder::decode_batch`] does, before any frame
    /// decodes.
    fn decode_batch(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeIntoResult],
    ) {
        self.decode_batch_with_workers(frames, decoded, outcomes, NonZeroUsize::MIN);
    }

    fn decode_batch_with_workers(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeIntoResult],
        workers: NonZeroUsize,
    ) {
        let n = self.frame_len();
        assert_eq!(
            decoded.len(),
            frames.len(),
            "a batch needs one decoded word per frame"
        );
        assert_eq!(
            outcomes.len(),
            frames.len(),
            "a batch needs one outcome per frame"
        );
        for (index, llrs) in frames.iter().enumerate() {
            assert_eq!(
                llrs.len(),
                n,
                "frame {index} has {} LLRs, the decoder takes {n}",
                llrs.len()
            );
        }

        // The inner decoder cuts a batch into the same waves, so each wave
        // takes the route the whole batch would give it.
        let full_n = self.rm_code.params().full_n;
        for (index, wave) in frames.chunks(LANES).enumerate() {
            let first = index * LANES;
            let slots = first..first + wave.len();
            for (llrs, full) in wave.iter().zip(self.prepared.chunks_exact_mut(full_n)) {
                self.rm_code.prepare_llrs_into(llrs, full);
            }
            let mut views: [&[Llr]; LANES] = [&[]; LANES];
            for (view, full) in views.iter_mut().zip(self.prepared.chunks_exact(full_n)) {
                *view = full;
            }
            let codewords = &mut self.codewords[..wave.len()];
            self.inner.decode_batch_with_workers(
                &views[..wave.len()],
                codewords,
                &mut outcomes[slots.clone()],
                workers,
            );
            for (word, codeword) in decoded[slots].iter_mut().zip(codewords.iter()) {
                self.rm_code.natural_order_message_into(codeword, word);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::AwgnChannel;
    use crate::ldpc::nr_5g::Nr5gRateMatchedDecoder;
    use crate::ldpc::nr_5g::NrBaseGraph;
    use crate::ldpc::{DecoderAlgorithm, LaneBackend, QuasiCyclicLdpc};
    use crate::test_support::{bpsk_awgn_llrs, ldpc_batch_routes as routes};
    use crate::traits::block::BlockEncoder;
    use crate::traits::conformance::{batch_soft_decoder_contract, ConvergenceMix};
    use crate::traits::IterativeSoftDecoder;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    const SEED: u64 = 0x2b61_9d0e;
    const CAP: usize = 20;

    /// Frames of the test set: two full waves and a final wave of one frame.
    const FRAMES: usize = 2 * LANES + 1;

    /// Noise deviations of consecutive frames relative to a code's operating
    /// deviation, from clean to undecodable, so that a wave holds frames of
    /// each kind.
    const SIGMA_LADDER: [f64; 6] = [0.5, 1.0, 2.2, 0.9, 1.7, 1.1];

    /// A rate-matched code with its operating noise deviation.
    struct Case {
        code: Nr5gRateMatchedCode,
        sigma: f64,
    }

    /// Codes of both base graphs with punctured systematic columns, truncated
    /// parity and filler bits.
    fn cases() -> Vec<Case> {
        [
            (NrBaseGraph::Bg1, 600, 200, 0.9),
            (NrBaseGraph::Bg2, 256, 49, 1.0),
        ]
        .into_iter()
        .map(|(base_graph, n, k, sigma)| {
            let code = QuasiCyclicLdpc::nr_5g_rate_matched(base_graph, n, k).unwrap();
            let params = code.params();
            assert!(params.num_punctured_systematic > 0, "{base_graph:?}");
            assert!(params.num_punctured_parity > 0, "{base_graph:?}");
            assert!(params.num_shortened > 0, "{base_graph:?}");
            Case { code, sigma }
        })
        .collect()
    }

    /// [`FRAMES`] random messages of `case` and their transmitted words
    /// through AWGN, frame `f` at the deviation its entry of [`SIGMA_LADDER`]
    /// scales.
    fn noisy_frames(case: &Case) -> (Vec<BitVec>, Vec<Vec<Llr>>) {
        let mut rng = StdRng::seed_from_u64(SEED);
        (0..FRAMES)
            .map(|f| {
                let message = BitVec::random(case.code.k(), &mut rng);
                let sent = case.code.encode(&message).unwrap();
                let sigma = case.sigma * SIGMA_LADDER[f % SIGMA_LADDER.len()];
                let channel = AwgnChannel::from_variance(sigma * sigma);
                let llrs = bpsk_awgn_llrs(&sent, &channel, &mut rng);
                (message, llrs)
            })
            .unzip()
    }

    /// A decoder of `case` whose lane route runs `backend`, one of the
    /// backends of [`routes`].
    fn decoder_on(
        backend: LaneBackend,
        case: &Case,
        algorithm: DecoderAlgorithm,
        cap: usize,
        selectors: DecodeSelectors,
    ) -> Nr5gRateMatchedBatchDecoder {
        let decoder = Nr5gRateMatchedBatchDecoder::with_selectors(
            case.code.clone(),
            DecoderConfig::new(algorithm, true),
            selectors,
        )
        .with_max_iterations(cap);
        match backend {
            LaneBackend::Portable => decoder.with_portable_lanes(),
            LaneBackend::Avx2 => decoder,
        }
    }

    /// Runs the shared contract for `algorithm` under `selectors` on
    /// `backend`, against the single-frame decoder of the same algorithm.
    fn assert_batch_contract(
        case: &Case,
        frames: &[Vec<Llr>],
        algorithm: DecoderAlgorithm,
        (selectors, backend, full_wave): (DecodeSelectors, LaneBackend, BatchRoute),
    ) {
        let mut decoder = decoder_on(backend, case, algorithm, CAP, selectors);
        assert_eq!(decoder.frame_len(), case.code.n());
        assert_eq!(decoder.decoded_len(), case.code.k());
        assert_eq!(decoder.batch_granularity(), LANES);
        assert_eq!(decoder.max_iterations(), CAP);
        assert_eq!(decoder.batch_route(LANES), full_wave);

        let mut single = Nr5gRateMatchedDecoder::with_config(
            case.code.clone(),
            DecoderConfig::new(algorithm, true),
        );
        batch_soft_decoder_contract(
            &mut decoder,
            |llrs| single.decode_iterative(llrs, CAP),
            frames,
            ConvergenceMix::EarlyLateAndNonConverging,
        );
    }

    #[test]
    fn min_sum_batches_satisfy_the_batch_contract_on_each_route() {
        let algorithm = DecoderAlgorithm::NormalizedMinSum(0.75);
        for case in cases() {
            let (_, frames) = noisy_frames(&case);
            for route in routes() {
                assert_batch_contract(&case, &frames, algorithm, route);
            }
        }
    }

    #[test]
    fn sum_product_batches_satisfy_the_batch_contract_on_the_single_frame_route() {
        for case in cases() {
            let (_, frames) = noisy_frames(&case);
            let (lane_selectors, backend, _) = routes().swap_remove(0);
            assert_batch_contract(
                &case,
                &frames,
                DecoderAlgorithm::SumProduct,
                (lane_selectors, backend, BatchRoute::SingleFrame),
            );
        }
    }

    #[test]
    fn a_zero_cap_equals_the_single_frame_decoder() {
        for case in cases() {
            let (_, frames) = noisy_frames(&case);
            for (selectors, backend, _) in routes() {
                let algorithm = DecoderAlgorithm::NormalizedMinSum(0.75);
                let mut decoder = decoder_on(backend, &case, algorithm, 0, selectors);
                let mut single = Nr5gRateMatchedDecoder::with_config(
                    case.code.clone(),
                    DecoderConfig::new(algorithm, true),
                );
                batch_soft_decoder_contract(
                    &mut decoder,
                    |llrs| single.decode_iterative(llrs, 0),
                    &frames,
                    ConvergenceMix::Any,
                );
            }
        }
    }

    #[test]
    fn clean_frames_decode_to_their_messages() {
        for case in cases() {
            let mut rng = StdRng::seed_from_u64(SEED);
            let messages: Vec<BitVec> = (0..FRAMES)
                .map(|_| BitVec::random(case.code.k(), &mut rng))
                .collect();
            let frames: Vec<Vec<Llr>> = messages
                .iter()
                .map(|message| {
                    let sent = case.code.encode(message).unwrap();
                    (0..sent.len())
                        .map(|i| Llr::new(if sent.get(i) { -10.0 } else { 10.0 }))
                        .collect()
                })
                .collect();
            let views: Vec<&[Llr]> = frames.iter().map(Vec::as_slice).collect();
            for (selectors, backend, _) in routes() {
                let algorithm = DecoderAlgorithm::NormalizedMinSum(0.75);
                let mut decoder = decoder_on(backend, &case, algorithm, CAP, selectors);
                let mut decoded = vec![BitVec::new(); FRAMES];
                let mut outcomes = vec![DecodeIntoResult::default(); FRAMES];
                decoder.decode_batch(&views, &mut decoded, &mut outcomes);
                assert_eq!(decoded, messages, "{:?}", decoder.selectors());
                assert!(outcomes.iter().all(|outcome| outcome.converged));
            }
        }
    }

    #[test]
    fn the_default_constructor_reads_the_active_coding_section() {
        let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 49).unwrap();
        let decoder = Nr5gRateMatchedBatchDecoder::new(code).with_max_iterations(CAP);
        assert_eq!(decoder.selectors(), tuning::active().section.decode());
    }

    fn decode_with_shapes(frame_len: usize, words: usize, outcomes: usize) {
        let mut decoder = Nr5gRateMatchedBatchDecoder::with_selectors(
            QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 49).unwrap(),
            DecoderConfig::new(DecoderAlgorithm::MinSum, true),
            DecodeSelectors::CONSERVATIVE,
        )
        .with_max_iterations(CAP);
        let frame = vec![Llr::zero(); frame_len];
        decoder.decode_batch(
            &[&frame, &frame],
            &mut vec![BitVec::new(); words],
            &mut vec![DecodeIntoResult::default(); outcomes],
        );
    }

    #[test]
    #[should_panic(expected = "frame 0 has 255 LLRs, the decoder takes 256")]
    fn a_frame_of_another_length_panics() {
        decode_with_shapes(255, 2, 2);
    }

    #[test]
    #[should_panic(expected = "a batch needs one decoded word per frame")]
    fn a_missing_decoded_word_panics() {
        decode_with_shapes(256, 1, 2);
    }

    #[test]
    #[should_panic(expected = "a batch needs one outcome per frame")]
    fn a_missing_outcome_panics() {
        decode_with_shapes(256, 2, 3);
    }
}

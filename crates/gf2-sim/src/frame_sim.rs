//! Deterministic single-frame DVB-T2 BICM-AWGN simulation kernel.
//! [`DvbT2BicmFrameSim::simulate_frame`] draws the transmitted BBFRAME and the
//! AWGN noise from the supplied [`WorkerCtx`]'s RNG, which the dispatcher
//! ([`run_snr_point`](crate::parallel::run_snr_point)) has reseeked to the
//! frame's global-index offset, so the outcome is a function of the global
//! frame index.

use crate::EsN0Db;
use std::sync::{Arc, Mutex};

use rand::Rng as _;

use crate::EbN0Db;
use gf2_coding::dvb_t2_bicm_harness::{box_muller_cos, BicmAwgnChannel};
use gf2_coding::ldpc::dvb_t2::bit_interleaver::{DvbT2Modcod, DvbT2Modulation};
use gf2_coding::ldpc::dvb_t2::concat::DvbT2Concat;
use gf2_coding::ldpc::dvb_t2::FrameSize;
use gf2_coding::ldpc::DecoderConfig;
use gf2_coding::modem::DemapMethod;
use gf2_coding::simulation::count_bit_errors;
use gf2_coding::CodeRate;
use gf2_core::BitVec;

use crate::batch::LlrBatch;
use crate::error::BuildError;
use crate::parallel::{FrameOutcome, WorkerCtx};
use crate::presets::dvb_t2::invalid_modcod;
use crate::stage::Stage;
use crate::stages::{DecodeScratch, DvbT2Decode};

/// A DVB-T2 BICM-AWGN single-frame simulator for one MODCOD and Es/N0 point.
///
/// Clones share the codec and have independent [`DvbT2Decode`] scratch. Give
/// each worker its own clone to decode concurrently.
pub struct DvbT2BicmFrameSim {
    rate: CodeRate,
    modulation: DvbT2Modulation,
    decoder: DecoderConfig,
    demap: DemapMethod,
    codec: Arc<DvbT2Concat>,
    decode: DvbT2Decode,
    decode_scratch: Mutex<DecodeScratch>,
    /// Transmit and demodulate chain; this kernel supplies the noise draws.
    channel: Arc<BicmAwgnChannel>,
    bits_per_symbol: usize,
    k: usize,
    es_n0_db: EsN0Db,
    /// Per-axis noise standard deviation `sigma = sqrt(sigma_sq)`.
    sigma: f32,
    /// Per-symbol total complex noise variance `N0 = 2 * sigma_sq`.
    noise_var: f32,
}

impl std::fmt::Debug for DvbT2BicmFrameSim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvbT2BicmFrameSim")
            .field("rate", &self.rate)
            .field("modulation", &self.modulation)
            .field("decoder", &self.decoder)
            .field("demap", &self.demap)
            .field("es_n0_db", &self.es_n0_db)
            .field("k", &self.k)
            .finish_non_exhaustive()
    }
}

impl Clone for DvbT2BicmFrameSim {
    fn clone(&self) -> Self {
        Self {
            codec: Arc::clone(&self.codec),
            decode: DvbT2Decode::new(Arc::clone(&self.codec)),
            decode_scratch: Mutex::default(),
            channel: Arc::clone(&self.channel),
            ..*self
        }
    }
}

impl DvbT2BicmFrameSim {
    /// Builds a frame simulator for a DVB-T2 MODCOD at a fixed Es/N0 point.
    ///
    /// The codec is built for [`FrameSize::Normal`] (n = 64800) with `decoder`
    /// applied.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::InvalidModcod`] if the bit interleaver does
    /// not support `rate`.
    pub fn new(
        rate: CodeRate,
        modulation: DvbT2Modulation,
        es_n0_db: EsN0Db,
        decoder: DecoderConfig,
        demap: DemapMethod,
    ) -> Result<Self, BuildError> {
        let mut codec = DvbT2Concat::new(FrameSize::Normal, rate);
        codec.set_decoder_config(decoder);

        let bits_per_symbol = modulation.bits_per_cell();

        let modcod = DvbT2Modcod::new(FrameSize::Normal, rate, modulation);
        let channel = Arc::new(
            BicmAwgnChannel::new(modcod, demap).map_err(|_| invalid_modcod(rate, modulation))?,
        );

        // Both conversions take the unrounded f64 `es_n0_db`, so sigma and N0
        // correspond to the same SNR.
        let sigma = crate::channels::es_n0_db_to_sigma(es_n0_db);
        let noise_var = crate::channels::es_n0_db_to_n0(es_n0_db);

        let k = codec.k_bch();
        let codec = Arc::new(codec);
        let decode = DvbT2Decode::new(Arc::clone(&codec));

        Ok(Self {
            rate,
            modulation,
            decoder,
            demap,
            codec,
            decode,
            decode_scratch: Mutex::default(),
            channel,
            bits_per_symbol,
            k,
            es_n0_db,
            sigma,
            noise_var,
        })
    }

    /// Builds a frame simulator from a channel Eb/N0, converted to Es/N0 by
    /// the BICM offset `10*log10(m * r)`.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_eb_n0_db(
        rate: CodeRate,
        modulation: DvbT2Modulation,
        eb_n0_db: EbN0Db,
        decoder: DecoderConfig,
        demap: DemapMethod,
    ) -> Result<Self, BuildError> {
        let es_n0_db = eb_n0_db.to_es_n0_db(modulation.bits_per_cell(), rate.fraction());
        Self::new(rate, modulation, es_n0_db, decoder, demap)
    }

    /// The information-bit count `k` per frame (BBFRAME size).
    #[inline]
    #[must_use]
    pub fn k(&self) -> usize {
        self.k
    }

    /// The FECFRAME codeword length `n_ldpc` (the LLR count per frame).
    #[inline]
    #[must_use]
    pub fn n_ldpc(&self) -> usize {
        self.codec.n_ldpc()
    }

    /// The DVB-T2 LDPC code this simulator decodes.
    #[inline]
    #[must_use]
    pub fn ldpc_code(&self) -> gf2_coding::ldpc::LdpcCode {
        self.codec.ldpc_code()
    }

    /// The LDPC belief-propagation decoder configuration.
    #[inline]
    #[must_use]
    pub fn decoder_config(&self) -> DecoderConfig {
        self.decoder
    }

    /// The LDPC code rate.
    #[inline]
    #[must_use]
    pub fn rate(&self) -> CodeRate {
        self.rate
    }

    /// The DVB-T2 modulation order.
    #[inline]
    #[must_use]
    pub fn modulation(&self) -> DvbT2Modulation {
        self.modulation
    }

    /// The soft-demap method.
    #[inline]
    #[must_use]
    pub fn demap(&self) -> DemapMethod {
        self.demap
    }

    /// The per-axis AWGN noise standard deviation `sigma`.
    #[inline]
    #[must_use]
    pub fn sigma(&self) -> f32 {
        self.sigma
    }

    /// The per-symbol total complex AWGN noise variance (`N0 = 2 sigma^2`).
    #[inline]
    #[must_use]
    pub fn noise_var(&self) -> f32 {
        self.noise_var
    }

    /// The Es/N0 (dB) this simulator runs at.
    #[inline]
    #[must_use]
    pub fn es_n0_db(&self) -> EsN0Db {
        self.es_n0_db
    }

    /// The Eb/N0 (dB) equivalent of this simulator's Es/N0 at code rate `rate`.
    #[must_use]
    pub fn eb_n0_db(&self, rate: CodeRate) -> EbN0Db {
        self.es_n0_db
            .to_eb_n0_db(self.bits_per_symbol, rate.fraction())
    }

    /// Simulates one frame: random `k`-bit BBFRAME, BCH+LDPC encode,
    /// interleave, cell demultiplex and map, per-axis Box-Muller AWGN, soft demap with the
    /// channel `N0`, deinterleave, soft decode, information-bit error count.
    ///
    /// All randomness comes from `ctx`'s RNG, which the dispatcher positions
    /// by global frame index. A frame is
    /// errored iff any information bit differs. A non-converged LDPC decode
    /// keeps its best-effort BBFRAME estimate, and `iterations` is the BP
    /// iteration count on both the converged and the non-converged arm. The
    /// bit-error count is the Hamming distance between the transmitted
    /// BBFRAME and that estimate.
    ///
    /// # Complexity
    ///
    /// Dominated by one LDPC belief-propagation decode (`O(iters · edges)`).
    pub fn simulate_frame(&self, ctx: &mut WorkerCtx) -> FrameOutcome {
        let FramePrep { message, llrs } = self.prepare_frame(ctx);
        let (decoded, iterations) = {
            let mut scratch = self.decode_scratch.lock().expect("decode scratch poisoned");
            let decoded = self
                .decode
                .process(&LlrBatch::new(vec![llrs]), &mut scratch)
                .expect("DVB-T2 CPU decode stage is infallible");
            (decoded, scratch.iterations[0])
        };

        let bit_errors = count_bit_errors(&message, &decoded.frames[0]) as u64;
        FrameOutcome {
            errored: bit_errors > 0,
            iterations,
            info_bits: self.k as u64,
            bit_errors,
            extra: (),
        }
    }

    /// CPU batch-prep half of one frame: draws the BBFRAME and the AWGN
    /// realisation and returns the transmitted message with the channel LLRs,
    /// omitting the decode of [`simulate_frame`](Self::simulate_frame).
    ///
    /// All randomness comes from `ctx`'s RNG.
    ///
    /// # Complexity
    ///
    /// O(`n_ldpc`) encode + interleave + cell map + demap (no BP decode).
    pub fn prepare_frame(&self, ctx: &mut WorkerCtx) -> FramePrep {
        let rng = ctx.rng_mut();
        let message = random_bitvec(self.k, rng);
        let codeword = self.codec.encode(&message);
        let llrs = self.channel.transmit_and_demodulate_with_noise(
            &codeword,
            self.sigma,
            self.noise_var,
            || {
                let u1 = rng.random::<f64>();
                let u2 = rng.random::<f64>();
                box_muller_cos(u1, u2)
            },
        );
        FramePrep { message, llrs }
    }

    /// CPU decode tail of the hybrid path: BCH-decodes the GPU LDPC
    /// hard-decision codeword and counts information-bit errors against
    /// `message`, reporting the supplied `iterations`.
    ///
    /// # Panics
    ///
    /// Panics if `ldpc_codeword.len() != n_ldpc()`.
    ///
    /// # Complexity
    ///
    /// O(`k_ldpc`) BCH decode.
    #[must_use]
    pub fn decode_codeword_to_outcome(
        &self,
        message: &BitVec,
        ldpc_codeword: &BitVec,
        iterations: u64,
    ) -> FrameOutcome {
        let decoded = self.codec.decode_bch_from_ldpc_codeword(ldpc_codeword);
        let bit_errors = count_bit_errors(message, &decoded) as u64;
        FrameOutcome {
            errored: bit_errors > 0,
            iterations,
            info_bits: self.k as u64,
            bit_errors,
            extra: (),
        }
    }
}

/// Output of [`DvbT2BicmFrameSim::prepare_frame`]: the transmitted message and
/// the channel LLRs the device LDPC decoder consumes.
#[derive(Debug, Clone, PartialEq)]
pub struct FramePrep {
    /// The transmitted BBFRAME (`k` information bits).
    pub message: BitVec,
    /// The channel LLRs (`n_ldpc` values), one per FECFRAME bit.
    pub llrs: Vec<gf2_coding::Llr>,
}

/// Builds a `len_bits`-bit [`BitVec`] from a `rand 0.9` RNG, one `u64` draw
/// per word, with the padding bits beyond `len_bits` zeroed.
///
/// `gf2_core::BitVec::random` takes a `rand 0.8` RNG. The topology executor
/// draws its BBFRAME with this helper, so its RNG stream position matches
/// [`DvbT2BicmFrameSim::simulate_frame`]'s.
#[inline]
pub(crate) fn random_bitvec<R: rand::Rng>(len_bits: usize, rng: &mut R) -> BitVec {
    if len_bits == 0 {
        return BitVec::new();
    }
    let num_words = len_bits.div_ceil(64);
    let mut data: Vec<u64> = (0..num_words).map(|_| rng.random::<u64>()).collect();
    let tail = len_bits & 63;
    if tail != 0 {
        let mask = (1u64 << tail) - 1;
        let last = num_words - 1;
        data[last] &= mask;
    }
    BitVec::from_words(data, len_bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_coding::ldpc::dvb_t2::concat::ConcatError;
    use gf2_coding::ldpc::DecoderAlgorithm;
    use std::num::NonZeroUsize;

    #[test]
    fn new_rejects_a_rate_the_interleaver_does_not_support() {
        for rate in [CodeRate::Rate4_5, CodeRate::Rate5_6] {
            let sim = DvbT2BicmFrameSim::new(
                rate,
                DvbT2Modulation::Qam64,
                EsN0Db(10.0),
                DecoderConfig::default(),
                DemapMethod::MaxLog,
            );
            assert!(matches!(sim.err(), Some(BuildError::InvalidModcod { .. })));
        }
    }

    #[test]
    fn simulate_frame_matches_scalar_nonconverged_decode() {
        let sim = DvbT2BicmFrameSim::new(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
            EsN0Db(-5.0),
            DecoderConfig::default(),
            DemapMethod::MaxLog,
        )
        .unwrap();
        let outcome = sim.simulate_frame(&mut WorkerCtx::new(11, sim.es_n0_db().into()));

        // Replay the same RNG stream through the preparation half and the
        // codec, which reports the failure explicitly.
        let prep = sim.prepare_frame(&mut WorkerCtx::new(11, sim.es_n0_db().into()));
        let Err(ConcatError::LdpcDecodeFailed {
            bbframe,
            iterations,
        }) = sim.codec.decode_soft_counted(&prep.llrs)
        else {
            panic!("a frame at -5 dB Es/N0 must not converge");
        };
        let expected = (0..sim.k())
            .filter(|&i| prep.message.get(i) != bbframe.get(i))
            .count() as u64;

        assert!(outcome.errored);
        assert!(outcome.bit_errors > 0);
        assert_eq!(outcome.bit_errors, expected);
        assert_eq!(outcome.iterations, iterations as u64);
        assert_eq!(outcome.info_bits, sim.k() as u64);
        assert_eq!(
            sim.decode_scratch.lock().unwrap().iterations,
            [outcome.iterations]
        );
    }

    #[test]
    fn test_frame_sim_constructs_normal_frame() {
        let sim = DvbT2BicmFrameSim::new(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
            EsN0Db(6.25),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        assert!(sim.k() > 0);
        assert!((sim.es_n0_db().0 - 6.25).abs() < 1e-9);
    }

    #[test]
    fn test_single_frame_above_threshold_decodes() {
        use crate::parallel::{run_snr_point, StopRule};
        let sim = DvbT2BicmFrameSim::new(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
            EsN0Db(9.0),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        let counters = run_snr_point(
            7,
            sim.es_n0_db().into(),
            StopRule::frames(1),
            NonZeroUsize::new(1).unwrap(),
            || sim.clone(),
            |_, ctx, s| s.simulate_frame(ctx),
        );
        assert_eq!(counters.frames, 1);
        assert_eq!(counters.errors, 0, "frame above threshold must decode");
    }

    #[test]
    fn test_from_eb_n0_constructs_sim() {
        let sim = DvbT2BicmFrameSim::from_eb_n0_db(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
            EbN0Db(5.0),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        assert!(sim.k() > 0);
        assert!(sim.n_ldpc() > sim.k());
        let roundtrip = sim.eb_n0_db(CodeRate::Rate1_2);
        assert!(
            (roundtrip.0 - 5.0).abs() < 0.5,
            "eb_n0 roundtrip: {roundtrip}"
        );
    }

    #[test]
    fn from_eb_n0_converts_at_the_rate_of_every_accepted_code() {
        for rate in [
            CodeRate::Rate1_2,
            CodeRate::Rate3_5,
            CodeRate::Rate2_3,
            CodeRate::Rate3_4,
        ] {
            let sim = DvbT2BicmFrameSim::from_eb_n0_db(
                rate,
                DvbT2Modulation::Qam16,
                EbN0Db(5.0),
                DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
                DemapMethod::ExactLogMap,
            )
            .unwrap();
            assert_eq!(
                sim.es_n0_db(),
                EbN0Db(5.0).to_es_n0_db(4, rate.fraction()),
                "{rate}"
            );
        }
    }

    #[test]
    fn test_all_accessor_methods() {
        let sim = DvbT2BicmFrameSim::new(
            CodeRate::Rate2_3,
            DvbT2Modulation::Qam64,
            EsN0Db(7.0),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, false),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        assert!(sim.k() > 0, "k must be positive");
        assert!(sim.n_ldpc() > sim.k(), "n_ldpc must exceed k");
        let _code = sim.ldpc_code();
        let dc = sim.decoder_config();
        assert_eq!(dc.algorithm(), DecoderAlgorithm::SumProduct);
        assert_eq!(sim.rate(), CodeRate::Rate2_3);
        assert_eq!(sim.modulation(), DvbT2Modulation::Qam64);
        assert_eq!(sim.demap(), DemapMethod::ExactLogMap);
        assert!(sim.sigma() > 0.0, "sigma must be positive");
        assert!(
            (sim.noise_var() - 2.0 * sim.sigma() * sim.sigma()).abs() < 1e-4,
            "noise_var must equal 2*sigma^2"
        );
        assert!((sim.es_n0_db().0 - 7.0).abs() < 1e-9, "es_n0_db roundtrip");
        let eb = sim.eb_n0_db(CodeRate::Rate2_3);
        assert!(
            eb.0.is_finite() && eb > EbN0Db(0.0),
            "eb_n0_db must be finite positive"
        );
    }

    #[test]
    fn test_random_bitvec_zero_length_returns_empty() {
        use rand::SeedableRng;
        use rand_chacha::ChaCha20Rng;
        let mut rng = ChaCha20Rng::seed_from_u64(0);
        let bv = random_bitvec(0, &mut rng);
        assert_eq!(bv.len(), 0);
    }

    #[test]
    fn test_prepare_frame_and_decode_codeword_to_outcome() {
        let sim = DvbT2BicmFrameSim::new(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
            EsN0Db(9.0),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        let mut ctx = crate::parallel::WorkerCtx::new(42, sim.es_n0_db().into());
        let prep = sim.prepare_frame(&mut ctx);
        assert_eq!(prep.message.len(), sim.k(), "message has k bits");
        assert_eq!(prep.llrs.len(), sim.n_ldpc(), "llrs has n_ldpc entries");

        let codeword = gf2_core::BitVec::zeros(sim.n_ldpc());
        let outcome = sim.decode_codeword_to_outcome(&prep.message, &codeword, 10);
        assert_eq!(outcome.info_bits, sim.k() as u64);
        assert_eq!(outcome.iterations, 10);
    }
}

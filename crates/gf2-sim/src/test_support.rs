//! Deterministic LLR generation for tests and benches, compiled under
//! `cfg(test)` or the `test-support` feature.

use gf2_coding::Llr;
use gf2_core::BitVec;
use rand::RngCore;

/// The SplitMix64 generator, the default word source of [`AwgnLlrSource`].
#[derive(Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Starts the stream at state `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }
}

impl RngCore for SplitMix64 {
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    fn next_u64(&mut self) -> u64 {
        gf2_core::rng::splitmix64(&mut self.state)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(8) {
            chunk.copy_from_slice(&self.next_u64().to_le_bytes()[..chunk.len()]);
        }
    }
}

/// `len_bits` pseudo-random bits, one word of `rng` per 64, with a zero tail:
/// the message generator of the frame simulators.
pub fn random_bitvec<R: rand::Rng>(len_bits: usize, rng: &mut R) -> BitVec {
    crate::frame_sim::random_bitvec(len_bits, rng)
}

/// Deterministic BPSK-AWGN channel LLRs from the words of `R` and Box-Muller.
///
/// BPSK maps bit 0 to `+1` and bit 1 to `-1`. For received sample
/// `r = 1 - 2b + sigma·z` with `z ~ N(0, 1)`, the channel LLR is
/// `2·r/sigma²`, positive in favor of bit 0.
#[derive(Debug)]
pub struct AwgnLlrSource<R = SplitMix64> {
    words: R,
}

impl AwgnLlrSource {
    /// Creates a source whose SplitMix64 stream starts at `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self::from_rng(SplitMix64::new(seed))
    }
}

impl<R: RngCore> AwgnLlrSource<R> {
    /// Creates a source that draws from `words` at its current position.
    #[must_use]
    pub fn from_rng(words: R) -> Self {
        Self { words }
    }

    /// Top 53 bits / 2^53 ∈ [0, 1).
    fn next_uniform(&mut self) -> f64 {
        (self.words.next_u64() >> 11) as f64 * (1.0 / 9007199254740992.0)
    }

    /// One N(0, 1) draw via the Box-Muller cosine transform (two uniform
    /// draws per sample: `u1` then `u2`).
    fn next_normal(&mut self) -> f64 {
        let mut u1 = self.next_uniform();
        let u2 = self.next_uniform();
        if u1 < 1e-15 {
            u1 = 1e-15;
        }
        let r = (-2.0 * u1.ln()).sqrt();
        r * (std::f64::consts::TAU * u2).cos()
    }

    fn frame_for_symbols(&mut self, symbols: impl Iterator<Item = f64>, sigma: f64) -> Vec<Llr> {
        let variance = sigma * sigma;
        symbols
            .map(|symbol| {
                let r = symbol + self.next_normal() * sigma;
                Llr::new((2.0 * r / variance) as f32)
            })
            .collect()
    }

    /// One frame of channel LLRs for the **all-zero codeword** (every BPSK
    /// symbol `+1`) at noise std `sigma`.
    ///
    /// Draws exactly `2·n` `u64`s from the stream (two per sample), identical
    /// to [`frame_for_codeword`](Self::frame_for_codeword) over
    /// `BitVec::zeros(n)`.
    #[must_use]
    pub fn frame_all_zero(&mut self, n: usize, sigma: f64) -> Vec<Llr> {
        self.frame_for_symbols(std::iter::repeat_n(1.0, n), sigma)
    }

    /// One frame of channel LLRs over a transmitted codeword `cw` at noise
    /// std `sigma`. BPSK: bit `b` → `1 - 2b` (`+1` for 0, `-1` for 1).
    #[must_use]
    pub fn frame_for_codeword(&mut self, cw: &BitVec, sigma: f64) -> Vec<Llr> {
        let symbols = (0..cw.len()).map(|i| if cw.get(i) { -1.0 } else { 1.0 });
        self.frame_for_symbols(symbols, sigma)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_coding::modem::{
        BatchSoftDemapper, DemapInput, DemapMethod, ModemSpec, ReferenceSoftDemapper,
    };

    #[test]
    fn test_frame_llrs_match_bpsk_reference_demapper() {
        let demapper = ReferenceSoftDemapper::new(ModemSpec::<f64>::bpsk_with_scalar());
        let seed = 0x1234;
        let codeword = BitVec::from_bytes_le(&[0b1010_1010]);

        for sigma in [0.5_f64, 1.25] {
            let actual = AwgnLlrSource::new(seed).frame_for_codeword(&codeword, sigma);
            // Replay the frame's noise draws to pass the same received samples to the demapper.
            let mut replay = AwgnLlrSource::new(seed);
            let rx_i: [f64; 8] = std::array::from_fn(|i| {
                let symbol = if i.is_multiple_of(2) { 1.0 } else { -1.0 };
                symbol + replay.next_normal() * sigma
            });
            let mut reference = [Llr::new(0.0); 8];
            demapper.demap_llrs(
                DemapInput {
                    rx_i: &rx_i,
                    rx_q: &[0.0; 8],
                    gain_i: None,
                    gain_q: None,
                    noise_var: &[2.0 * sigma * sigma; 8],
                    method: DemapMethod::ExactLogMap,
                },
                &mut reference,
            );

            assert_eq!(actual.len(), reference.len());
            for ((r, llr), expected) in rx_i.into_iter().zip(actual).zip(reference) {
                let llr = llr.value();
                let expected = expected.value();
                // Allow for rounding when the demapper subtracts squared distances.
                let tolerance = f32::EPSILON * expected.abs().max(1.0);
                assert!(
                    (llr - expected).abs() <= tolerance,
                    "sigma={sigma}, r={r}: frame LLR={llr}, demapper LLR={expected}"
                );
            }
        }
    }

    #[test]
    fn test_splitmix64_reference_stream() {
        let mut src = AwgnLlrSource::new(0);
        // SplitMix64(seed = 0) reference outputs (`@/citation/Vigna2015`).
        assert_eq!(src.words.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(src.words.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(src.words.next_u64(), 0x06C4_5D18_8009_454F);
    }

    #[test]
    fn test_same_seed_bit_identical() {
        let mut a = AwgnLlrSource::new(0xDEAD_BEEF);
        let mut b = AwgnLlrSource::new(0xDEAD_BEEF);
        let fa = a.frame_all_zero(64, 0.95);
        let fb = b.frame_all_zero(64, 0.95);
        assert_eq!(fa, fb);
    }

    #[test]
    fn test_all_zero_equals_zero_codeword() {
        let mut a = AwgnLlrSource::new(0x1234);
        let mut b = AwgnLlrSource::new(0x1234);
        let fa = a.frame_all_zero(33, 0.8);
        let fb = b.frame_for_codeword(&BitVec::zeros(33), 0.8);
        assert_eq!(fa, fb);
    }

    #[test]
    fn test_codeword_bit_flips_sign() {
        let n = 16;
        let mut ones = BitVec::zeros(n);
        for i in 0..n {
            ones.set(i, true);
        }
        let mut a = AwgnLlrSource::new(99);
        let mut b = AwgnLlrSource::new(99);
        // Tiny sigma: noise is negligible, so signs are determined by the bit.
        let fz = a.frame_all_zero(n, 1e-3);
        let fo = b.frame_for_codeword(&ones, 1e-3);
        for i in 0..n {
            assert!(fz[i].value() > 0.0, "bit 0 -> positive LLR at {i}");
            assert!(fo[i].value() < 0.0, "bit 1 -> negative LLR at {i}");
        }
    }
}

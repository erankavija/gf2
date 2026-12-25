//! AWGN channel stage: additive white Gaussian noise on IQ symbol batches and
//! on real or complex symbol slices.

use crate::EsN0Db;
use rand::SeedableRng as _;
use rand_chacha::ChaCha20Rng;

use crate::batch::SymbolBatch;
use crate::channels::{assert_frame_budget, draw_standard_normal, max_frame_symbols};
use crate::error::StageError;
use crate::parallel::WorkerCtx;
use crate::stage::{ExecutionClass, Stage};

/// Per-stage scratch of the channel stages: a [`ChaCha20Rng`].
///
/// `Default` seeds the RNG with 0.
#[derive(Debug)]
pub struct ChannelScratch {
    /// The worker's noise RNG.
    pub rng: ChaCha20Rng,
}

impl Default for ChannelScratch {
    fn default() -> Self {
        Self {
            rng: ChaCha20Rng::seed_from_u64(0),
        }
    }
}

/// AWGN channel stage: adds circularly-symmetric complex Gaussian noise to
/// every symbol in a [`SymbolBatch`], or noise to caller-owned real
/// ([`apply_real`](Self::apply_real)) or complex
/// ([`apply_complex`](Self::apply_complex)) symbol slices.
///
/// The noise variance is `sigma^2 = 1 / (2 * 10^(Es/N0_dB / 10))` per axis.
///
/// A frame holds at most [`MAX_FRAME_SYMBOLS`](Self::MAX_FRAME_SYMBOLS)
/// symbols; the stage panics on a larger one. The frame count of a batch is
/// unbounded.
#[derive(Debug, Clone)]
pub struct Awgn {
    /// Channel Es/N0 in dB.
    es_n0_db: EsN0Db,
    /// Modulation order (bits/symbol).
    bits_per_symbol: usize,
    /// Per-axis noise standard deviation: `sqrt(1 / (2 * 10^(Es/N0_dB/10)))`.
    sigma: f32,
}

impl Awgn {
    /// The largest symbol count of one frame, whose draw fits the per-frame
    /// budget of [`FRAME_STRIDE`]` - `[`DEBUG_ASSERT_WORD_MARGIN`] ChaCha20
    /// words.
    ///
    /// [`FRAME_STRIDE`]: crate::parallel::FRAME_STRIDE
    /// [`DEBUG_ASSERT_WORD_MARGIN`]: crate::parallel::DEBUG_ASSERT_WORD_MARGIN
    pub const MAX_FRAME_SYMBOLS: usize = max_frame_symbols(2);

    /// Constructs an AWGN channel stage; `bits_per_symbol` does not enter the
    /// noise variance.
    #[must_use]
    pub fn new(es_n0_db: EsN0Db, bits_per_symbol: usize) -> Self {
        let sigma = crate::channels::es_n0_db_to_sigma(es_n0_db);
        Self {
            es_n0_db,
            bits_per_symbol,
            sigma,
        }
    }

    /// The Es/N0 in dB this channel was constructed with.
    #[inline]
    #[must_use]
    pub fn es_n0_db(&self) -> EsN0Db {
        self.es_n0_db
    }

    /// The modulation order in bits/symbol.
    #[inline]
    #[must_use]
    pub fn bits_per_symbol(&self) -> usize {
        self.bits_per_symbol
    }

    /// Per-axis noise standard deviation `sigma = sqrt(1 / (2 * 10^(Es/N0_dB/10)))`.
    #[inline]
    #[must_use]
    pub fn sigma(&self) -> f32 {
        self.sigma
    }

    /// Seeks `ctx`'s RNG to frame `frame_idx_in_worker` and applies AWGN noise.
    ///
    /// # Panics
    ///
    /// As [`apply`](Self::apply).
    pub fn apply_for_frame(
        &self,
        batch: &mut SymbolBatch,
        ctx: &mut WorkerCtx,
        frame_idx_in_worker: usize,
    ) {
        ctx.reseek_to_frame(frame_idx_in_worker);
        self.apply(batch, ctx.rng_mut());
    }

    /// Applies AWGN noise to `batch` in-place, drawing from `rng` at its
    /// current position.
    ///
    /// Each frame is [`apply_complex`](Self::apply_complex) on its lanes;
    /// frames draw consecutively, so a batch of `n` frames stays within `n`
    /// frame strides of the starting position.
    ///
    /// # Panics
    ///
    /// Panics before drawing if a frame of `batch` has more than
    /// [`MAX_FRAME_SYMBOLS`](Self::MAX_FRAME_SYMBOLS) symbols.
    pub fn apply(&self, batch: &mut SymbolBatch, rng: &mut ChaCha20Rng) {
        assert_frame_budget("AWGN", batch, Self::MAX_FRAME_SYMBOLS);
        for (i_frame, q_frame) in batch.i.iter_mut().zip(batch.q.iter_mut()) {
            self.apply_complex(i_frame, q_frame, rng);
        }
    }

    /// Adds AWGN noise to the real symbols `x` in-place, drawing from `rng` at
    /// its current position and allocating nothing.
    ///
    /// Draws one sample per symbol, 4 ChaCha20 32-bit words each, and none for
    /// a quadrature lane. The noise equals the in-phase noise
    /// [`apply`](Self::apply) adds to a one-frame batch.
    ///
    /// # Panics
    ///
    /// Panics before drawing if `x` has more than
    /// [`MAX_FRAME_SYMBOLS`](Self::MAX_FRAME_SYMBOLS) symbols.
    pub fn apply_real(&self, x: &mut [f32], rng: &mut ChaCha20Rng) {
        assert_symbol_budget(x.len());
        for xi in x.iter_mut() {
            *xi += draw_standard_normal(rng) * self.sigma;
        }
    }

    /// Adds AWGN noise to the complex symbols `(i[k], q[k])` in-place, drawing
    /// from `rng` at its current position and allocating nothing.
    ///
    /// Every in-phase sample is drawn first, then every quadrature sample, the
    /// draw order of
    /// [`BicmAwgnChannel::transmit_and_demodulate_with_noise`](gf2_coding::dvb_t2_bicm_harness::BicmAwgnChannel::transmit_and_demodulate_with_noise).
    /// Each sample consumes 4 ChaCha20 32-bit words.
    ///
    /// # Panics
    ///
    /// Panics before drawing if `i.len() != q.len()` or the symbol count
    /// exceeds [`MAX_FRAME_SYMBOLS`](Self::MAX_FRAME_SYMBOLS).
    pub fn apply_complex(&self, i: &mut [f32], q: &mut [f32], rng: &mut ChaCha20Rng) {
        assert_eq!(i.len(), q.len(), "AWGN I and Q lanes differ in length");
        assert_symbol_budget(i.len());
        self.apply_real(i, rng);
        self.apply_real(q, rng);
    }
}

/// Panics unless `symbols` fits [`Awgn::MAX_FRAME_SYMBOLS`].
fn assert_symbol_budget(symbols: usize) {
    assert!(
        symbols <= Awgn::MAX_FRAME_SYMBOLS,
        "AWGN frame has {symbols} symbols; a frame holds at most {} symbols",
        Awgn::MAX_FRAME_SYMBOLS
    );
}

impl Stage<SymbolBatch, SymbolBatch> for Awgn {
    type Scratch = ChannelScratch;
    type CpuFallback = Self;

    /// Adds AWGN noise to a copy of `input`, drawing from `scratch.rng`; never
    /// returns `Err`.
    ///
    /// # Panics
    ///
    /// As [`apply`](Self::apply).
    fn process(
        &self,
        input: &SymbolBatch,
        scratch: &mut ChannelScratch,
    ) -> Result<SymbolBatch, StageError> {
        let mut out = input.clone();
        self.apply(&mut out, &mut scratch.rng);
        Ok(out)
    }

    fn execution_class(&self) -> ExecutionClass {
        ExecutionClass::CpuOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::BatchSize;
    use rand::SeedableRng;

    fn make_batch(frames: usize, syms: usize) -> SymbolBatch {
        let i = vec![vec![1.0_f32; syms]; frames];
        let q = vec![vec![0.0_f32; syms]; frames];
        SymbolBatch::new(i, q)
    }

    #[test]
    fn test_awgn_new_sigma_formula() {
        // sigma = sqrt(1 / (2 * 10^(es_n0_db / 10)))
        let ch = Awgn::new(EsN0Db(0.0), 4);
        let expected = (1.0_f32 / 2.0).sqrt();
        assert!(
            (ch.sigma() - expected).abs() < 1e-6,
            "sigma mismatch at 0 dB"
        );
    }

    #[test]
    fn test_awgn_apply_preserves_mean() {
        let ch = Awgn::new(EsN0Db(10.0), 4);
        let input = make_batch(1, 1000);
        let mut batch = input.clone();
        let mut rng = ChaCha20Rng::seed_from_u64(42);
        ch.apply(&mut batch, &mut rng);
        let mean_i: f32 = batch.i[0].iter().sum::<f32>() / 1000.0;
        assert!(
            (mean_i - 1.0).abs() < 0.1,
            "mean I component too far from 1.0: {mean_i}"
        );
    }

    #[test]
    fn test_awgn_stage_process_clones_input() {
        let ch = Awgn::new(EsN0Db(10.0), 4);
        let input = make_batch(2, 100);
        let mut scratch = ChannelScratch::default();
        let out = ch.process(&input, &mut scratch).unwrap();
        assert_eq!(out.batch_size(), 2);
        assert_eq!(out.i[0].len(), 100);
    }

    /// Noise the batch path adds, drawn by hand: I lane then Q lane.
    fn oracle(ch: &Awgn, i: &mut [f32], q: Option<&mut [f32]>, rng: &mut ChaCha20Rng) {
        for x in i.iter_mut() {
            *x += draw_standard_normal(rng) * ch.sigma();
        }
        for x in q.into_iter().flatten() {
            *x += draw_standard_normal(rng) * ch.sigma();
        }
    }

    const LENGTHS: [usize; 8] = [0, 1, 2, 3, 63, 64, 65, 1001];

    #[test]
    fn apply_real_adds_the_in_phase_noise_of_a_one_frame_batch() {
        let ch = Awgn::new(EsN0Db(3.0), 2);
        for n in LENGTHS {
            let mut batch = make_batch(1, n);
            ch.apply(&mut batch, &mut ChaCha20Rng::seed_from_u64(7));
            let mut x = vec![1.0_f32; n];
            let mut rng = ChaCha20Rng::seed_from_u64(7);
            ch.apply_real(&mut x, &mut rng);
            assert_eq!(x, batch.i[0], "n = {n}");
            // Reference RNG: the batch draws n I samples then n Q samples.
            let mut reference = ChaCha20Rng::seed_from_u64(7);
            let mut expect = vec![1.0_f32; n];
            oracle(&ch, &mut expect, None, &mut reference);
            assert_eq!(x, expect, "n = {n}");
        }
    }

    #[test]
    fn apply_real_draws_no_quadrature_samples() {
        let ch = Awgn::new(EsN0Db(3.0), 2);
        for n in LENGTHS {
            let mut x = vec![0.0_f32; n];
            let mut rng = ChaCha20Rng::seed_from_u64(9);
            ch.apply_real(&mut x, &mut rng);
            assert_eq!(rng.get_word_pos(), 4 * n as u128, "n = {n}");
        }
    }

    #[test]
    fn apply_complex_adds_the_noise_of_a_one_frame_batch() {
        let ch = Awgn::new(EsN0Db(3.0), 2);
        for n in LENGTHS {
            let mut batch = make_batch(1, n);
            let mut rng_b = ChaCha20Rng::seed_from_u64(11);
            ch.apply(&mut batch, &mut rng_b);
            let mut i = vec![1.0_f32; n];
            let mut q = vec![0.0_f32; n];
            let mut rng = ChaCha20Rng::seed_from_u64(11);
            ch.apply_complex(&mut i, &mut q, &mut rng);
            assert_eq!((&i, &q), (&batch.i[0], &batch.q[0]), "n = {n}");
            assert_eq!(rng.get_word_pos(), 8 * n as u128, "n = {n}");
            assert_eq!(rng.get_word_pos(), rng_b.get_word_pos(), "n = {n}");
            let mut reference = ChaCha20Rng::seed_from_u64(11);
            let mut ei = vec![1.0_f32; n];
            let mut eq = vec![0.0_f32; n];
            oracle(&ch, &mut ei, Some(&mut eq), &mut reference);
            assert_eq!((i, q), (ei, eq), "n = {n}");
        }
    }

    #[test]
    fn apply_consumes_frames_consecutively() {
        let ch = Awgn::new(EsN0Db(3.0), 2);
        let mut batch = make_batch(3, 65);
        let mut rng = ChaCha20Rng::seed_from_u64(5);
        ch.apply(&mut batch, &mut rng);
        let mut reference = ChaCha20Rng::seed_from_u64(5);
        for f in 0..3 {
            let mut i = vec![1.0_f32; 65];
            let mut q = vec![0.0_f32; 65];
            oracle(&ch, &mut i, Some(&mut q), &mut reference);
            assert_eq!((&i, &q), (&batch.i[f], &batch.q[f]), "frame {f}");
        }
    }

    #[test]
    #[should_panic(expected = "differ in length")]
    fn apply_complex_rejects_unequal_lanes() {
        let ch = Awgn::new(EsN0Db(3.0), 2);
        ch.apply_complex(
            &mut [0.0; 3],
            &mut [0.0; 2],
            &mut ChaCha20Rng::seed_from_u64(0),
        );
    }
}

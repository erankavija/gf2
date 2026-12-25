//! Slice and point logic of the LDPC BLER sweep: seeded all-zero-codeword
//! frames, decoded per slice through one [`BatchSoftDecoder`]. The noise of a
//! frame is fixed by the base seed, the Es/N0 of its point and its index.

use std::num::NonZeroUsize;
use std::ops::Range;

use gf2_core::BitVec;
use rayon::prelude::*;

use gf2_coding::ldpc::{DecodedWord, DecoderAlgorithm, DecoderConfig, LdpcBatchDecoder};
use gf2_coding::traits::{BatchSoftDecoder, DecodeIntoResult};
use gf2_coding::{LdpcCode, Llr};

use gf2_sim::channels::es_n0_db_to_sigma_f64;
use gf2_sim::parallel::WorkerCtx;
use gf2_sim::test_support::AwgnLlrSource;
use gf2_sim::EsN0Db;

/// Normalization factor of the min-sum decoder of the sweep.
pub const NMS_SCALE: f32 = 0.75;

/// Frames per slice, the unit of work of one task.
pub const SLICE_FRAMES: u64 = 32;

/// Frames between two checks of the error target, which bounds the overshoot.
/// The 64 slices keep a pool of up to 64 workers busy.
pub const WAVE_FRAMES: u64 = 64 * SLICE_FRAMES;

/// Returns the batch decoder of the sweep: normalized min-sum with early
/// termination, decoding message words, with the active decode selectors.
///
/// # Panics
///
/// Panics if the parity-check matrix of `code` is rank deficient.
#[must_use]
pub fn sweep_decoder(code: LdpcCode, max_iter: usize) -> Box<dyn BatchSoftDecoder> {
    let cfg = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(NMS_SCALE), true);
    Box::new(
        LdpcBatchDecoder::with_config(code, cfg)
            .with_max_iterations(max_iter)
            .with_decoded_word(DecodedWord::Message),
    )
}

/// Counts the frame errors among the all-zero-codeword frames `frames` of the
/// point at `es_n0_db`, decoded as one batch by `dec`. Frame `g` draws its
/// noise from the [`WorkerCtx`] of `seed` and the point, seeked to `g`. A frame error is a nonzero bit in the decoded message. Decode
/// concurrency is the active Rayon pool width, or one outside a Rayon worker.
///
/// # Panics
///
/// Panics if a frame index does not fit in `usize` or `dec` rejects frames of
/// `frame_len` LLRs.
pub fn slice_errors(
    dec: &mut dyn BatchSoftDecoder,
    seed: u64,
    es_n0_db: EsN0Db,
    frames: Range<u64>,
) -> u64 {
    let n = dec.frame_len();
    let sigma = es_n0_db_to_sigma_f64(es_n0_db);
    let mut ctx = WorkerCtx::new(seed, es_n0_db.into());
    let llrs: Vec<Vec<Llr>> = frames
        .map(|g| {
            let g = usize::try_from(g).expect("frame index fits usize");
            ctx.reseek_to_frame(g);
            let llrs = AwgnLlrSource::from_rng(ctx.rng_mut()).frame_all_zero(n, sigma);
            ctx.debug_assert_frame_budget(g);
            llrs
        })
        .collect();
    let views: Vec<&[Llr]> = llrs.iter().map(Vec::as_slice).collect();
    let mut decoded = vec![BitVec::new(); views.len()];
    let mut outcomes = vec![DecodeIntoResult::default(); views.len()];
    let workers = NonZeroUsize::new(
        rayon::current_thread_index().map_or(1, |_| rayon::current_num_threads()),
    )
    .expect("Rayon pools have at least one worker");
    dec.decode_batch_with_workers(&views, &mut decoded, &mut outcomes, workers);
    decoded
        .iter()
        .filter(|word| (0..word.len()).any(|i| word.get(i)))
        .count() as u64
}

/// Decodes one Es/N0 point until `target_errors` frame errors or `max_frames`
/// frames, whichever first, and returns `(frames, errors)`.
///
/// Each [`SLICE_FRAMES`]-frame slice runs [`slice_errors`] with its own
/// [`sweep_decoder`] on the rayon pool. The error target is checked after every
/// [`WAVE_FRAMES`] frames, so the counts for a fixed seed do not depend on the
/// worker count.
pub fn run_point(
    code: &LdpcCode,
    seed: u64,
    es_n0_db: EsN0Db,
    max_frames: u64,
    target_errors: u64,
    max_iter: usize,
) -> (u64, u64) {
    let mut frames_done: u64 = 0;
    let mut errors: u64 = 0;

    while frames_done < max_frames && errors < target_errors {
        let wave_end = (frames_done + WAVE_FRAMES).min(max_frames);
        let slice_starts: Vec<u64> = (frames_done..wave_end)
            .step_by(SLICE_FRAMES as usize)
            .collect();
        errors += slice_starts
            .par_iter()
            .map(|&slice_start| {
                let slice_end = (slice_start + SLICE_FRAMES).min(wave_end);
                let mut dec = sweep_decoder(code.clone(), max_iter);
                slice_errors(&mut *dec, seed, es_n0_db, slice_start..slice_end)
            })
            .sum::<u64>();
        frames_done = wave_end;
    }
    (frames_done, errors)
}

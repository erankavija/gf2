//! Frame error counts of the BLER sweep equal those of an independent
//! per-frame `decode_iterative` loop, for one worker and for the default pool,
//! an early stop does not depend on the worker count, and no two frames of a seed share noise.

use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use std::sync::{Arc, Mutex};

use aff3ct_ldpc_gaps::bler_sweep::{run_point, slice_errors, NMS_SCALE, SLICE_FRAMES, WAVE_FRAMES};
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig, LdpcDecoder, QuasiCyclicLdpc};
use gf2_coding::traits::{BatchSoftDecoder, DecodeIntoResult, IterativeSoftDecoder};
use gf2_coding::{LdpcCode, Llr};
use gf2_core::BitVec;
use gf2_sim::channels::es_n0_db_to_sigma_f64;
use gf2_sim::parallel::{frame_word_pos, point_key};
use gf2_sim::test_support::AwgnLlrSource;
use gf2_sim::EsN0Db;
use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng as _;

const MAX_ITER: usize = 20;
const FRAMES: u64 = 3 * SLICE_FRAMES + 5;

fn reference_errors(code: &LdpcCode, seed: u64, es_n0_db: EsN0Db) -> u64 {
    let cfg = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(NMS_SCALE), true);
    let mut dec = LdpcDecoder::with_config(code.clone(), cfg);
    let mut errors = 0;
    for g in 0..FRAMES as usize {
        let mut rng = ChaCha20Rng::from_seed(point_key(seed, es_n0_db.into()).to_bytes());
        rng.set_word_pos(frame_word_pos(g));
        let llrs =
            AwgnLlrSource::from_rng(rng).frame_all_zero(code.n(), es_n0_db_to_sigma_f64(es_n0_db));
        let res = dec.decode_iterative(&llrs, MAX_ITER);
        errors += u64::from((0..res.decoded_bits.len()).any(|i| res.decoded_bits.get(i)));
    }
    errors
}

#[test]
fn sweep_errors_match_single_frame_path_across_workers() {
    let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121)
        .unwrap()
        .mother_code()
        .clone();
    let mut seen_errors = false;
    let seed = 0xB1E5;
    for es_n0_db in [-7.1, -4.6, -2.1].map(EsN0Db) {
        let expected = reference_errors(&code, seed, es_n0_db);
        seen_errors |= expected > 0;

        let one = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (frames, errors) =
            one.install(|| run_point(&code, seed, es_n0_db, FRAMES, u64::MAX, MAX_ITER));
        assert_eq!(
            (frames, errors),
            (FRAMES, expected),
            "one worker, {es_n0_db} dB"
        );

        let (frames, errors) = run_point(&code, seed, es_n0_db, FRAMES, u64::MAX, MAX_ITER);
        assert_eq!(
            (frames, errors),
            (FRAMES, expected),
            "pool default, {es_n0_db} dB"
        );
    }
    assert!(seen_errors, "no point produced a frame error");
}

#[test]
fn early_stop_does_not_depend_on_the_worker_count() {
    let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121)
        .unwrap()
        .mother_code()
        .clone();
    let counts = [1, 2, 3].map(|workers| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(|| run_point(&code, 0xB1E5, EsN0Db(-7.1), 2 * WAVE_FRAMES, 1, MAX_ITER))
    });
    assert_eq!(counts[0].0, WAVE_FRAMES, "the point stops early");
    assert!(counts[0].1 > 0, "the error target is reached");
    assert_eq!(counts, [counts[0]; 3]);
}

/// Records the unit-variance noise of each frame it is given.
struct NoiseRecorder {
    sigma: f64,
    frames: Arc<Mutex<Vec<Vec<i64>>>>,
}

impl BatchSoftDecoder for NoiseRecorder {
    fn frame_len(&self) -> usize {
        16
    }

    fn decoded_len(&self) -> usize {
        16
    }

    fn batch_granularity(&self) -> usize {
        1
    }

    fn decode_batch(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        _outcomes: &mut [DecodeIntoResult],
    ) {
        decoded.fill(BitVec::zeros(16));
        // An LLR is 2(1 + sigma z)/sigma^2. Rounding z to 2^-10 removes the
        // error of its `f32` form.
        self.frames.lock().unwrap().extend(frames.iter().map(|f| {
            f.iter()
                .map(|llr| {
                    let received = f64::from(llr.value()) * self.sigma * self.sigma / 2.0;
                    ((received - 1.0) / self.sigma * 1024.0).round() as i64
                })
                .collect()
        }));
    }
}

/// Unit noise of the frames of two slices.
fn unit_noise(seed: u64, es_n0_db: f64) -> Vec<Vec<i64>> {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let mut recorder = NoiseRecorder {
        sigma: es_n0_db_to_sigma_f64(EsN0Db(es_n0_db)),
        frames: frames.clone(),
    };
    for slice in [0..SLICE_FRAMES, SLICE_FRAMES..2 * SLICE_FRAMES] {
        slice_errors(&mut recorder, seed, EsN0Db(es_n0_db), slice);
    }
    let taken = frames.lock().unwrap().clone();
    taken
}

#[test]
fn frames_of_every_slice_and_point_draw_their_own_noise() {
    let mut noise = unit_noise(42, -1.0);
    assert_eq!(noise, unit_noise(42, -1.0));
    noise.extend(unit_noise(42, -0.8));
    let count = noise.len();
    noise.sort();
    noise.dedup();
    assert_eq!(noise.len(), count);
}

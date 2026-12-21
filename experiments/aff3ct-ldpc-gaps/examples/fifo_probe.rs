//! Untimed correctness controls for the fixed-wave comparison (@/issue/f768c925).
//! Pass the directory containing the two recorded bundles to verify them too.
#![forbid(unsafe_code)]

use aff3ct_ldpc_gaps::batch::{config, structured_corpus_code, ArmPolicy, BatchWorker};
use aff3ct_ldpc_gaps::refill::{earliest_free, Lanes, Output, PackedWorker, Schedule, Span, Trace};
use aff3ct_ldpc_gaps::refill_cost::check_family;
use gf2_coding::ldpc::{BatchRoute, LaneBackend, LdpcCode, LdpcDecoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::DecodeOutcome;
use gf2_kernels_simd::ldpc_lanes::LANES;
use std::cmp::Ordering;

const CAP: usize = 50;
const ALPHA: f32 = 0.75;
const ROUTE: BatchRoute = BatchRoute::Lane(LaneBackend::Avx2);

fn assert_same(output: &Output, reference: &Output) {
    if let Some(mismatch) = output.mismatch(reference) {
        panic!("{mismatch}");
    }
}

fn assert_same_trace(trace: &Trace, reference: &Trace) {
    if let Some(mismatch) = trace.mismatch(reference) {
        panic!("{mismatch}");
    }
}

fn production(code: &LdpcCode, frames: &[&[Llr]]) -> Output {
    let mut batch = ROUTE
        .build_decoder(code, config(ALPHA, true), CAP, frames.len())
        .unwrap();
    let mut out = Output::new(frames.len(), code.n());
    batch.decode_batch_with_posteriors(frames, &mut out.words, &mut out.outcomes, &mut out.post);
    assert_eq!(batch.last_wave_route(), Some(ROUTE));
    out
}

fn reference(code: &LdpcCode, frames: &[&[Llr]]) -> Output {
    let mut single = LdpcDecoder::with_config(code.clone(), config(ALPHA, true));
    let mut out = Output::new(frames.len(), code.n());
    for (i, &llrs) in frames.iter().enumerate() {
        out.outcomes[i] = single.decode_codeword_into(llrs, CAP, &mut out.words[i]);
        out.post[i * code.n()..][..code.n()].copy_from_slice(single.posterior_llrs());
    }
    out
}

fn replay(code: &LdpcCode, frames: &[&[Llr]], schedule: Schedule, single: &Output) -> Trace {
    let mut lanes = Lanes::new(code, CAP, ALPHA).unwrap();
    let mut run = |span| {
        let mut out = Output::new(frames.len(), code.n());
        let mut trace = Trace::new(span, frames.len());
        lanes.decode(frames, &mut out, schedule, &mut trace);
        assert_same(&out, single);
        // The offline oracle never supplies a duration to the scheduler.
        let oracle = earliest_free(schedule, &single.outcomes);
        assert_eq!(
            trace.history.len(),
            oracle.len(),
            "{schedule:?} vector iterations"
        );
        for (tick, (actual, required)) in trace.history.iter().zip(&oracle).enumerate() {
            assert_eq!(actual, required, "{schedule:?} tick {tick}");
        }
        let mut completed = vec![0; frames.len()];
        for (tick, slots) in oracle.iter().enumerate() {
            for &frame in slots.iter().flatten() {
                completed[frame] = tick + 1;
            }
        }
        if schedule == Schedule::FixedEnd {
            for wave in completed.chunks_mut(LANES) {
                wave.fill(*wave.iter().max().unwrap());
            }
        }
        for (frame, tick) in completed.into_iter().enumerate() {
            assert_eq!(
                trace.emitted_at[frame],
                Some(tick),
                "{schedule:?} emission of frame {frame}"
            );
        }
        assert_eq!(trace.closed, oracle.len());
        assert_eq!(trace.active_rows.len(), oracle.len());
        let scans = if schedule == Schedule::FixedEnd {
            frames.len().div_ceil(LANES)
        } else {
            0
        };
        assert_eq!(trace.terminal_rows.len(), scans);
        trace
    };
    let observed = run(Span::Kernels);
    let empty = run(Span::Empty);
    assert_same_trace(&empty, &observed);
    observed
}

// Ordering of active syndrome visits (FIFO relative to fixed) excludes
// extra terminal scans. Only compare the direction on the recorded bundles.
fn verify(code: &LdpcCode, llrs: &[f32]) -> (Vec<DecodeOutcome>, Ordering) {
    assert_eq!(llrs.len() % code.n(), 0);
    let frames = Llr::from_f32_slice(llrs)
        .chunks_exact(code.n())
        .collect::<Vec<_>>();
    let single = reference(code, &frames);
    assert_same(&production(code, &frames), &single);
    let run = |schedule| replay(code, &frames, schedule, &single);
    let end = run(Schedule::FixedEnd);
    let barrier = run(Schedule::FixedRetire);
    assert_eq!(end.history, barrier.history);
    assert_eq!(end.active_rows, barrier.active_rows);
    let fifo = run(Schedule::Fifo);
    check_whole(
        code,
        llrs,
        &single,
        [
            (Schedule::FixedEnd, &end),
            (Schedule::FixedRetire, &barrier),
            (Schedule::Fifo, &fifo),
        ],
    );
    let visits = |trace: &Trace| trace.active_rows.iter().sum::<usize>();
    (single.outcomes, visits(&fifo).cmp(&visits(&barrier)))
}

fn synthetic() {
    // Negative singleton cannot converge. Its companion chain continues
    // passing messages through the cap while successful neighbors retire.
    let code = LdpcCode::from_edges(3, 5, &[(0, 0), (1, 1), (1, 2), (2, 2), (2, 3)]);
    let mut llrs = Vec::new();
    for i in 0..3 * LANES + 3 {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        let x = sign * (i + 1) as f32;
        let stubborn = matches!(i % 9, 1 | 4 | 7);
        llrs.extend([
            if stubborn { -2.0 } else { 2.0 },
            x,
            x,
            x,
            if i == 0 { -0.0 } else { -x },
        ]);
    }
    for count in [1, LANES - 1, LANES, LANES + 1, 2 * LANES, 3 * LANES + 3] {
        let (outcomes, _) = verify(&code, &llrs[..count * code.n()]);
        for (i, outcome) in outcomes.iter().enumerate() {
            let passed = !matches!(i % 9, 1 | 4 | 7);
            assert_eq!(outcome.converged, passed);
            assert_eq!(outcome.iterations, if passed { 1 } else { CAP });
        }
    }
}

fn check_whole(code: &LdpcCode, llrs: &[f32], single: &Output, controls: [(Schedule, &Trace); 3]) {
    let count = single.outcomes.len();
    let decisions = single
        .words
        .iter()
        .flat_map(|word| (0..code.k()).map(move |bit| u8::from(word.get(bit))))
        .collect::<Vec<_>>();
    let mut fixed = BatchWorker::new(code, config(ALPHA, true), CAP, count, ROUTE).unwrap();
    fixed.decode_batch(llrs);
    assert_eq!(fixed.outcomes(), single.outcomes);
    assert_eq!(fixed.decisions, decisions);

    let check = |worker: &PackedWorker| {
        assert!(worker.output().post.is_empty());
        assert_eq!(worker.output().outcomes, single.outcomes);
        assert_eq!(worker.output().words, single.words);
        assert_eq!(worker.decisions(), decisions);
    };
    for (schedule, reference) in controls {
        let mut worker = PackedWorker::new(code, count, CAP, ALPHA).unwrap();
        worker.call(llrs, schedule, &mut ());
        check(&worker);
        for span in [Span::Kernels, Span::Empty] {
            let mut trace = Trace::new(span, count);
            worker.call(llrs, schedule, &mut trace);
            check(&worker);
            assert_same_trace(&trace, reference);
        }
    }
}

fn bundles(root: &std::path::Path) {
    use aff3ct_ldpc_gaps::{arm::DecoderCase, workload::Workload};
    for (bundle, id, corpus, expected_direction) in [
        (
            "dvb-t2-r12-waterfall",
            "dvb-t2-r12",
            "dvb-t2-r12",
            Ordering::Less,
        ),
        (
            "nr-bg1-z384-mother",
            "nr-bg1-z384",
            "nr-bg1-r12",
            Ordering::Greater,
        ),
    ] {
        let w = Workload::load(&DecoderCase {
            bundle: root.join(bundle).to_str().unwrap().into(),
            code: corpus.into(),
            iteration_cap: CAP as u32,
            normalization_factor: ALPHA,
            syndrome_stopping: true,
            batch_size: 128,
            quality_frames: 128,
            decisions_out: None,
        })
        .unwrap();
        let m = &w.manifest;
        assert_eq!((m.frames, m.seed), (128, 42));
        let code = structured_corpus_code(&w).unwrap();
        check_family(bundle, m, &code).unwrap();
        println!("{id} esn0_db={} seed={}", m.esn0_db, m.seed);
        let (_, direction) = verify(&code, &w.llrs);
        assert_eq!(direction, expected_direction, "{id} active syndrome visits");
        println!("{id} controls passed");
    }
}

fn main() {
    assert_eq!(LaneBackend::detected(), LaneBackend::Avx2);
    synthetic();
    println!("synthetic checks passed");
    if let Some(dir) = std::env::args_os().nth(1) {
        bundles(std::path::Path::new(&dir));
    }
}

#[test]
fn immediate_refill_with_partial_waves() {
    if LaneBackend::detected() == LaneBackend::Avx2 {
        synthetic();
    }
}

#[test]
fn seeded_mixed_iterations() {
    use rand::{Rng, SeedableRng};
    if LaneBackend::detected() != LaneBackend::Avx2 {
        return;
    }
    let code = gf2_coding::test_support::ldpc_batch_code();
    let mut rng = rand::rngs::StdRng::seed_from_u64(0xf768_c925);
    let llrs = (0..(5 * LANES + 1) * code.n())
        .map(|_| rng.gen_range(-4_i32..=8) as f32)
        .collect::<Vec<_>>();
    let (outcomes, _) = verify(&code, &llrs);
    assert!(outcomes
        .iter()
        .any(|o| o.iterations > 1 && o.iterations < CAP));
}

#[test]
fn matched_barrier_uses_retiring_syndrome() {
    if LaneBackend::detected() != LaneBackend::Avx2 {
        return;
    }
    let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
    let failing = [Llr::new(-1.0), Llr::new(0.0)];
    let passing = [Llr::new(1.0), Llr::new(0.0)];
    let mut frames = vec![passing.as_slice(); LANES + 1];
    frames[0] = &failing;
    let mut out = Output::new(frames.len(), code.n());
    let mut trace = Trace::new(Span::Kernels, frames.len());
    Lanes::new(&code, CAP, ALPHA).unwrap().decode(
        &frames,
        &mut out,
        Schedule::FixedRetire,
        &mut trace,
    );
    let single = reference(&code, &frames);
    assert_same(&out, &single);
    assert_eq!(
        trace.history,
        earliest_free(Schedule::FixedRetire, &single.outcomes)
    );
    assert!(
        trace.terminal_rows.is_empty(),
        "barrier must match FIFO terminal policy"
    );
}

#[test]
fn empty_span_leaves_both_kernels_outside() {
    use aff3ct_ldpc_gaps::refill::{Observe, Slots};
    use aff3ct_ldpc_gaps::refill_cost::check_family;
    use std::cell::RefCell;
    #[derive(Debug, PartialEq)]
    enum Event {
        Begin,
        Work,
        End,
    }
    use Event::*;
    struct Probe<'a>(Span, &'a RefCell<Vec<Event>>);
    impl Observe for Probe<'_> {
        fn span(&self) -> Span {
            self.0
        }
        fn before(&mut self, _: Slots, _: [usize; LANES], _: u8, _: u8) {
            self.1.borrow_mut().push(Begin);
        }
        fn after(&mut self) {
            self.1.borrow_mut().push(End);
        }
    }
    for (span, expected) in [
        (Span::Kernels, [Begin, Work, End]),
        (Span::Empty, [Begin, End, Work]),
    ] {
        let events = RefCell::new(Vec::new());
        Probe(span, &events).step(std::array::from_fn(Some), [0; LANES], u8::MAX, 0, || {
            events.borrow_mut().push(Work)
        });
        assert_eq!(events.into_inner(), expected);
    }
}

#[test]
fn packed_worker_forwards_each_observer() {
    if LaneBackend::detected() != LaneBackend::Avx2 {
        return;
    }
    let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
    let mut worker = PackedWorker::new(&code, 1, CAP, ALPHA).unwrap();
    let llrs = [1.0, -3.0];
    for span in [Span::Kernels, Span::Empty] {
        let mut trace = Trace::new(span, 1);
        worker.call(&llrs, Schedule::Fifo, &mut trace);
        assert!(worker.output().post.is_empty());
        assert_eq!(trace.emitted_at, [Some(1)]);
    }
}

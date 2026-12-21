//! Untimed correctness controls for the fixed-wave comparison (@/issue/f768c925).
//! Pass the directory containing the two recorded bundles to verify them too.
#![forbid(unsafe_code)]

use aff3ct_ldpc_gaps::batch::{config, structured_corpus_code, ArmPolicy, BatchWorker};
use gf2_coding::ldpc::{BatchRoute, EdgeLayout, LaneBackend, LdpcCode, LdpcDecoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::DecodeOutcome;
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::{detect, F32x8, LaneMask, LaneMinSumRule, LdpcLaneFns, LANES};
use std::cmp::Ordering;
use std::hint::black_box;

const CAP: usize = 50;
const ALPHA: f32 = 0.75;
const ROUTE: BatchRoute = BatchRoute::Lane(LaneBackend::Avx2);
type Slots = [Option<usize>; LANES];

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Schedule {
    // Same barrier in both. FixedEnd repeats the occupied-lane syndrome
    // and emits at wave end. FixedRetire emits on retirement like FIFO.
    FixedEnd,
    FixedRetire,
    Fifo,
}

struct Output {
    words: Vec<BitVec>,
    outcomes: Vec<DecodeOutcome>,
    post: Vec<Llr>,
}
impl Output {
    fn new(count: usize, n: usize) -> Self {
        Self {
            words: vec![BitVec::new(); count],
            outcomes: vec![DecodeOutcome::default(); count],
            post: vec![Llr::zero(); n * count],
        }
    }

    fn assert_same(&self, reference: &Self) {
        assert_eq!(self.outcomes, reference.outcomes);
        assert_eq!(self.words, reference.words);
        assert_eq!(self.post.len(), reference.post.len());
        for (i, (a, b)) in self.post.iter().zip(&reference.post).enumerate() {
            assert_eq!(a.value().to_bits(), b.value().to_bits(), "posterior {i}");
        }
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

// The oracle assigns each next frame at the earliest free lane time.
// Ties break by lane index. In the fixed control, a new wave waits for all lanes.
fn expected(schedule: Schedule, results: &[DecodeOutcome]) -> Vec<Slots> {
    let mut free = [0; LANES];
    let mut history: Vec<Slots> = Vec::new();
    for (i, result) in results.iter().enumerate() {
        let lane = match schedule {
            Schedule::FixedEnd | Schedule::FixedRetire => {
                if i % LANES == 0 {
                    free.fill(history.len());
                }
                i % LANES
            }
            Schedule::Fifo => (0..LANES).min_by_key(|&j| free[j]).unwrap(),
        };
        let first = free[lane];
        free[lane] += result.iterations;
        history.resize(history.len().max(free[lane]), [None; LANES]);
        for slots in &mut history[first..free[lane]] {
            assert!(slots[lane].replace(i).is_none());
        }
    }
    history
}

struct Lanes {
    layout: EdgeLayout,
    kernels: LdpcLaneFns,
    channel: Vec<F32x8>,
    belief: Vec<F32x8>,
    outgoing: Vec<F32x8>,
    incoming: Vec<F32x8>,
    hard: Vec<u8>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Span {
    #[default]
    Kernels,
    Empty,
}

trait Observe {
    fn span(&self) -> Span {
        Span::Kernels
    }
    fn step(&mut self, slots: Slots, ages: [usize; LANES], active: u8, kernels: impl FnOnce()) {
        let span = self.span();
        self.before(slots, ages, active);
        // Keep one callback pair for every issued step in either case.
        // The empty span still executes both kernels before the syndrome.
        match span {
            Span::Kernels => {
                kernels();
                self.after();
            }
            Span::Empty => {
                self.after();
                kernels();
            }
        }
    }
    fn before(&mut self, _slots: Slots, _ages: [usize; LANES], _active: u8) {}
    fn after(&mut self) {}
    fn emitted(&mut self, _frame: usize) {}
    fn syndrome(&mut self, _visited: usize, _terminal: bool) {}
}
impl Observe for () {}

#[derive(Default)]
struct Trace {
    span: Span,
    history: Vec<Slots>,
    closed: usize,
    active_rows: Vec<usize>,
    terminal_rows: Vec<usize>,
    emitted_at: Vec<Option<usize>>,
}
impl Trace {
    // Each before hook checks masks and local ages against the slot history.
    fn assert_same(&self, reference: &Self) {
        assert_eq!(self.history, reference.history);
        assert_eq!(self.closed, reference.closed);
        assert_eq!(self.emitted_at, reference.emitted_at);
        assert_eq!(self.active_rows, reference.active_rows);
        assert_eq!(self.terminal_rows, reference.terminal_rows);
    }

    fn new(span: Span, frames: usize) -> Self {
        Self {
            span,
            emitted_at: vec![None; frames],
            ..Self::default()
        }
    }
}
impl Observe for Trace {
    fn span(&self) -> Span {
        self.span
    }
    fn after(&mut self) {
        self.closed += 1;
        assert_eq!(self.closed, self.history.len());
    }
    fn before(&mut self, slots: Slots, ages: [usize; LANES], active: u8) {
        assert_ne!(active, 0);
        for (lane, slot) in slots.iter().enumerate() {
            assert_eq!(slot.is_some(), active & (1 << lane) != 0);
            if let Some(frame) = slot {
                let prior = self
                    .history
                    .iter()
                    .rev()
                    .take_while(|row| row[lane] == Some(*frame))
                    .count();
                assert_eq!(ages[lane], prior, "wrong local iteration for {frame}");
            }
        }
        self.history.push(slots);
    }
    fn emitted(&mut self, frame: usize) {
        assert!(self.emitted_at[frame].replace(self.closed).is_none());
    }
    fn syndrome(&mut self, visited: usize, terminal: bool) {
        if terminal {
            self.terminal_rows.push(visited);
        } else {
            assert_eq!(self.closed, self.active_rows.len() + 1);
            self.active_rows.push(visited);
        }
    }
}

impl Lanes {
    fn new(code: &LdpcCode) -> Self {
        let layout = EdgeLayout::from_parity_check(code.tanner_matrix());
        Self {
            kernels: detect().expect("requires AVX2"),
            channel: vec![F32x8::ZERO; layout.n()],
            belief: vec![F32x8::ZERO; layout.n()],
            outgoing: vec![F32x8::ZERO; layout.edges()],
            incoming: vec![F32x8::ZERO; layout.edges()],
            hard: vec![0; layout.n()],
            layout,
        }
    }

    // A full wave transposes at once, as in LdpcBatchDecoder. Only a
    // partial replacement must merge state with the surviving columns.
    fn initialize(&mut self, frames: &[&[Llr]], slots: Slots, reset: u8) {
        let mut sources = [&[][..]; LANES];
        for (lane, slot) in slots.iter().enumerate() {
            if let Some(i) = slot {
                sources[lane] = frames[*i];
            }
        }
        if reset == u8::MAX {
            for (var, channel) in self.channel.iter_mut().enumerate() {
                let mut values = F32x8::ZERO;
                let mut bits = 0u8;
                for (lane, frame) in sources.iter().enumerate() {
                    if !frame.is_empty() {
                        values.0[lane] = frame[var].value();
                        bits |= u8::from(frame[var].hard_decision()) << lane;
                    }
                }
                *channel = values;
                self.hard[var] = bits;
            }
            self.belief.copy_from_slice(&self.channel);
            self.incoming.fill(F32x8::ZERO);
            for (edge, &var) in self.outgoing.iter_mut().zip(self.layout.check_edge_var()) {
                *edge = self.channel[var as usize];
            }
            return;
        }
        for (var, channel) in self.channel.iter_mut().enumerate() {
            let mut mask = reset;
            self.hard[var] &= !reset;
            while mask != 0 {
                let l = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let value = sources[l][var];
                channel.0[l] = value.value();
                self.belief[var].0[l] = value.value();
                self.hard[var] |= u8::from(value.hard_decision()) << l;
            }
        }
        for ((outgoing, incoming), &var) in self
            .outgoing
            .iter_mut()
            .zip(&mut self.incoming)
            .zip(self.layout.check_edge_var())
        {
            let mut mask = reset;
            while mask != 0 {
                let l = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                outgoing.0[l] = self.channel[var as usize].0[l];
                incoming.0[l] = 0.0;
            }
        }
    }

    // Private equivalent of batch.rs::failing_lanes, including early exit.
    fn failing(&self, active: u8, observer: &mut impl Observe, terminal: bool) -> u8 {
        let mut failed = 0;
        let mut visited = 0;
        for bounds in self.layout.check_offsets().windows(2) {
            visited += 1;
            let edges = &self.layout.check_edge_var()[bounds[0] as usize..bounds[1] as usize];
            let parity = edges
                .iter()
                .fold(0u8, |bits, &var| bits ^ self.hard[var as usize]);
            failed |= parity & active;
            if failed == active {
                break;
            }
        }
        observer.syndrome(visited, terminal);
        failed
    }

    fn emit(
        &self,
        out: &mut Output,
        frame: usize,
        lane: usize,
        age: usize,
        failed: u8,
        observer: &mut impl Observe,
    ) {
        let word = &mut out.words[frame];
        word.clear();
        for &bits in &self.hard {
            word.push_bit(bits & (1 << lane) != 0);
        }
        let passed = failed & (1 << lane) == 0;
        out.outcomes[frame] = DecodeOutcome {
            iterations: age,
            converged: passed,
            syndrome_check_passed: passed,
            queries: None,
        };
        if !out.post.is_empty() {
            let n = self.layout.n();
            for (posterior, value) in out.post[frame * n..][..n].iter_mut().zip(&self.belief) {
                *posterior = Llr::new(value.0[lane]);
            }
        }
        observer.emitted(frame);
    }

    fn decode(
        &mut self,
        frames: &[&[Llr]],
        out: &mut Output,
        schedule: Schedule,
        observer: &mut impl Observe,
    ) {
        assert_eq!(frames.len(), out.words.len());
        assert_eq!(frames.len(), out.outcomes.len());
        assert!(frames.iter().all(|f| f.len() == self.layout.n()));
        let mut next = 0;
        while next < frames.len() {
            let first = next;
            let size = (frames.len() - first).min(LANES);
            let mut slots: Slots = std::array::from_fn(|l| (l < size).then_some(first + l));
            let mut ages = [0; LANES];
            next += size;
            self.initialize(frames, slots, u8::MAX);
            let occupied = u8::MAX >> (LANES - size);
            let mut active = occupied;
            while active != 0 {
                let layout = &self.layout;
                observer.step(slots, ages, active, || {
                    (self.kernels.check_step_fn)(
                        LaneMinSumRule::Normalized(ALPHA),
                        layout.check_offsets(),
                        &self.outgoing,
                        &mut self.incoming,
                    );
                    (self.kernels.variable_step_fn)(
                        LaneMask::from_bits(active),
                        layout.var_offsets(),
                        layout.var_edge_to_check_edge(),
                        &self.channel,
                        &self.incoming,
                        &mut self.belief,
                        &mut self.outgoing,
                        &mut self.hard,
                    );
                });
                let failed = self.failing(active, observer, false);
                let mut replacements = 0;
                for lane in 0..LANES {
                    let bit = 1 << lane;
                    if active & bit == 0 {
                        continue;
                    }
                    ages[lane] += 1;
                    if failed & bit != 0 && ages[lane] < CAP {
                        continue;
                    }
                    active &= !bit;
                    let frame = slots[lane].take().unwrap();
                    if schedule != Schedule::FixedEnd {
                        // This iteration's syndrome already covers every retiring lane.
                        // Freeze its complete output before handing the slot back.
                        self.emit(out, frame, lane, ages[lane], failed, observer);
                        ages[lane] = 0;
                        if schedule == Schedule::Fifo && next < frames.len() {
                            replacements |= bit;
                            slots[lane] = Some(next);
                            next += 1;
                            active |= bit;
                        }
                    }
                }
                if replacements != 0 {
                    self.initialize(frames, slots, replacements);
                }
            }
            if schedule == Schedule::FixedEnd {
                // Production retains terminated lanes through the end of each wave.
                let failed = self.failing(occupied, observer, true);
                for (lane, &age) in ages[..size].iter().enumerate() {
                    self.emit(out, first + lane, lane, age, failed, observer);
                }
            }
        }
    }
}

fn replay(code: &LdpcCode, frames: &[&[Llr]], schedule: Schedule, single: &Output) -> Trace {
    let mut lanes = Lanes::new(code);
    let mut run = |span| {
        let mut out = Output::new(frames.len(), code.n());
        let mut trace = Trace::new(span, frames.len());
        lanes.decode(frames, &mut out, schedule, &mut trace);
        out.assert_same(single);
        // The offline oracle never supplies a duration to the scheduler.
        let oracle = expected(schedule, &single.outcomes);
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
    empty.assert_same(&observed);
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
    production(code, &frames).assert_same(&single);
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
    replacement_is_local(&code, &llrs);
    for count in [1, LANES - 1, LANES, LANES + 1, 2 * LANES, 3 * LANES + 3] {
        let (outcomes, _) = verify(&code, &llrs[..count * code.n()]);
        for (i, outcome) in outcomes.iter().enumerate() {
            let passed = !matches!(i % 9, 1 | 4 | 7);
            assert_eq!(outcome.converged, passed);
            assert_eq!(outcome.iterations, if passed { 1 } else { CAP });
        }
    }
}

fn replacement_is_local(code: &LdpcCode, llrs: &[f32]) {
    let frames = Llr::from_f32_slice(llrs)
        .chunks_exact(code.n())
        .collect::<Vec<_>>();
    let mut lanes = Lanes::new(code);
    let mut slots: Slots = std::array::from_fn(Some);
    lanes.initialize(&frames, slots, u8::MAX);
    // Seed every message, belief and decision with an observable old value.
    lanes.incoming.fill(F32x8([1.25; LANES]));
    lanes.outgoing.fill(F32x8([-2.5; LANES]));
    lanes.belief.fill(F32x8([3.75; LANES]));
    lanes.hard.fill(0x55);
    slots[1] = Some(LANES);
    slots[6] = None;
    lanes.initialize(&frames, slots, 1 << 1);
    for (l, slot) in slots.into_iter().enumerate() {
        let unchanged = l != 1;
        for v in 0..code.n() {
            let channel = frames[slot.unwrap_or(l)][v];
            assert_eq!(lanes.channel[v].0[l].to_bits(), channel.value().to_bits());
            let expected = if unchanged { 3.75 } else { channel.value() };
            assert_eq!(lanes.belief[v].0[l].to_bits(), expected.to_bits());
            assert_eq!(
                lanes.hard[v] >> l & 1 != 0,
                if unchanged {
                    l % 2 == 0
                } else {
                    channel.hard_decision()
                }
            );
        }
        for (edge, &var) in lanes.layout.check_edge_var().iter().enumerate() {
            assert_eq!(
                lanes.incoming[edge].0[l],
                if unchanged { 1.25 } else { 0.0 }
            );
            let expected = if unchanged {
                -2.5
            } else {
                lanes.channel[var as usize].0[l]
            };
            assert_eq!(lanes.outgoing[edge].0[l].to_bits(), expected.to_bits());
        }
    }
}

// Both whole-call arms pack, build the same views, decode all words and
// extract k decisions. At 128 frames BatchWorker allocates views on the heap.
struct ReplayWorker {
    lanes: Lanes,
    packed: Vec<Llr>,
    out: Output,
    decisions: Vec<u8>,
    k: usize,
}

impl ReplayWorker {
    fn new(code: &LdpcCode, count: usize) -> Self {
        Self {
            lanes: Lanes::new(code),
            packed: vec![Llr::zero(); count * code.n()],
            out: Output::new(count, 0),
            decisions: vec![0; count * code.k()],
            k: code.k(),
        }
    }

    fn call(&mut self, llrs: &[f32], schedule: Schedule, observer: &mut impl Observe) {
        assert_eq!(llrs.len(), self.packed.len());
        for (slot, &llr) in self.packed.iter_mut().zip(llrs) {
            *slot = Llr::new(llr);
        }
        let frames = self
            .packed
            .chunks_exact(self.lanes.layout.n())
            .collect::<Vec<_>>();
        self.lanes
            .decode(black_box(&frames), &mut self.out, schedule, observer);
        for (word, frame) in self
            .out
            .words
            .iter()
            .zip(self.decisions.chunks_exact_mut(self.k))
        {
            for (position, bit) in frame.iter_mut().enumerate() {
                *bit = u8::from(word.get(position));
            }
        }
        black_box(&self.decisions);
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

    let check = |worker: &ReplayWorker| {
        assert!(worker.out.post.is_empty());
        assert_eq!(worker.out.outcomes, single.outcomes);
        assert_eq!(worker.out.words, single.words);
        assert_eq!(worker.decisions, decisions);
    };
    for (schedule, reference) in controls {
        let mut worker = ReplayWorker::new(code, count);
        worker.call(llrs, schedule, &mut ());
        check(&worker);
        for span in [Span::Kernels, Span::Empty] {
            let mut trace = Trace::new(span, count);
            worker.call(llrs, schedule, &mut trace);
            check(&worker);
            trace.assert_same(reference);
        }
    }
}

fn bundles(root: &std::path::Path) {
    use aff3ct_ldpc_gaps::{arm::DecoderCase, workload::Workload};
    let plan: serde_json::Value =
        serde_json::from_str(include_str!("../families/55c3e433-adopted-vs-aff3ct.json")).unwrap();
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
        let contract = &plan["codes"][id];
        let input = &contract["decoder_input"];
        assert_eq!(contract["decoder_code"]["h_sha256"], m.h_sha256);
        assert_eq!(input["llr_sha256"], m.llrs_sha256);
        assert_eq!(input["snr_db"], m.esn0_db);
        assert_eq!(
            input["codeword_source"],
            serde_json::to_value(m.codeword_source).unwrap()
        );
        assert_eq!(input["seed"], m.seed);
        assert_eq!(input["frames"], m.frames);
        assert_eq!((m.frames, m.seed), (128, 42));
        let code = structured_corpus_code(&w).unwrap();
        assert_eq!(contract["decoder_code"]["n"], code.n());
        assert_eq!(contract["decoder_code"]["k"], code.k());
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
    Lanes::new(&code).decode(&frames, &mut out, Schedule::FixedRetire, &mut trace);
    let single = reference(&code, &frames);
    out.assert_same(&single);
    assert_eq!(
        trace.history,
        expected(Schedule::FixedRetire, &single.outcomes)
    );
    assert!(
        trace.terminal_rows.is_empty(),
        "barrier must match FIFO terminal policy"
    );
}

#[test]
fn empty_span_leaves_both_kernels_outside() {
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
        fn before(&mut self, _: Slots, _: [usize; LANES], _: u8) {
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
        Probe(span, &events).step(std::array::from_fn(Some), [0; LANES], u8::MAX, || {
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
    let mut worker = ReplayWorker::new(&code, 1);
    let llrs = [1.0, -3.0];
    for span in [Span::Kernels, Span::Empty] {
        let mut trace = Trace::new(span, 1);
        worker.call(&llrs, Schedule::Fifo, &mut trace);
        assert!(worker.out.post.is_empty());
        assert_eq!(trace.emitted_at, [Some(1)]);
    }
}

#[test]
fn fifo_leaves_unfilled_slots_intact() {
    if LaneBackend::detected() != LaneBackend::Avx2 {
        return;
    }
    let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
    // Lane zero stays through the cap. The other lanes retire together
    // and only lane one gets a replacement, which itself retires next.
    for count in [LANES, LANES + 1] {
        let mut llrs = (1..=count)
            .flat_map(|i| [1.0, i as f32])
            .collect::<Vec<_>>();
        llrs[0] = -1.0;
        let mut worker = ReplayWorker::new(&code, count);
        worker.call(&llrs, Schedule::Fifo, &mut ());
        for lane in 0..LANES {
            let frame = if lane == 1 && count > LANES {
                LANES
            } else {
                lane
            };
            assert_eq!(
                worker.lanes.channel[1].0[lane],
                llrs[frame * 2 + 1],
                "lane {lane}"
            );
        }
    }
}

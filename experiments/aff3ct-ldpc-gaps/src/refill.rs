//! A packed lane worker that decodes a batch under fixed waves or under
//! immediate refill (`@/issue/f768c925`).
//!
//! The worker runs the production AVX2 check and variable kernels of
//! [`gf2_kernels_simd::ldpc_lanes`] with a private equivalent of the
//! production syndrome test, which is private to `gf2-coding`. Every
//! [`Schedule`] retires a frame on the iteration whose syndrome passes or at
//! the cap. [`Schedule::FixedEnd`] holds the outputs to the wave's end and
//! rescans every occupied lane there, as production does.
//! [`Schedule::FixedRetire`] keeps the wave barrier but emits each frame on
//! retirement from its retiring syndrome. [`Schedule::Fifo`] emits likewise
//! and hands the vacated lane to the next input frame at the next step. A
//! zero cap issues no step: every schedule emits the channel hard decisions
//! from one syndrome scan per wave.

use gf2_coding::ldpc::{EdgeLayout, LdpcCode};
use gf2_coding::llr::Llr;
use gf2_coding::traits::DecodeIntoResult;
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::{detect, F32x8, LaneMask, LaneMinSumRule, LdpcLaneFns, LANES};
use serde::Serialize;
use std::hint::black_box;

/// The frame index each lane holds at one issued step.
pub type Slots = [Option<usize>; LANES];

/// When a lane takes a new frame and when a retired frame is emitted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Schedule {
    /// Waves of [`LANES`] frames; outputs and a final syndrome scan of the
    /// occupied lanes at the wave's end.
    FixedEnd,
    /// Waves of [`LANES`] frames; each output emitted on retirement.
    FixedRetire,
    /// Emission on retirement and refill of the vacated lane at the next step.
    Fifo,
}

/// Per-frame codewords, outcomes and, when sized, posteriors of a call.
pub struct Output {
    pub words: Vec<BitVec>,
    pub outcomes: Vec<DecodeIntoResult>,
    /// `n` posteriors per frame, or empty to skip them.
    pub post: Vec<Llr>,
}

impl Output {
    /// Outputs of `count` frames with `n` posteriors each; `n == 0` skips
    /// posteriors.
    #[must_use]
    pub fn new(count: usize, n: usize) -> Self {
        Self {
            words: vec![BitVec::new(); count],
            outcomes: vec![DecodeIntoResult::default(); count],
            post: vec![Llr::zero(); n * count],
        }
    }

    /// The first difference from `reference` in outcomes, codewords or
    /// posterior bits, compared in frame order.
    #[must_use]
    pub fn mismatch(&self, reference: &Self) -> Option<String> {
        let frames = self.outcomes.len();
        if frames != reference.outcomes.len() || self.post.len() != reference.post.len() {
            return Some("frame or posterior count differs".to_owned());
        }
        for frame in 0..frames {
            if self.outcomes[frame] != reference.outcomes[frame] {
                return Some(format!("frame {frame} outcome differs"));
            }
            if self.words[frame] != reference.words[frame] {
                return Some(format!("frame {frame} codeword differs"));
            }
        }
        self.post
            .iter()
            .zip(&reference.post)
            .position(|(a, b)| a.value().to_bits() != b.value().to_bits())
            .map(|i| format!("posterior {i} differs"))
    }
}

/// What an observer's step interval brackets.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Span {
    /// The check and variable kernels.
    #[default]
    Kernels,
    /// Nothing; the kernels run after the interval closes.
    Empty,
}

/// Callbacks of [`Lanes::decode`]; `()` observes nothing and compiles away.
pub trait Observe {
    /// The interval [`Self::step`] brackets.
    fn span(&self) -> Span {
        Span::Kernels
    }
    /// Runs one issued step's `kernels` between [`Self::before`] and
    /// [`Self::after`], or after both for [`Span::Empty`]. `active` marks the
    /// lanes iterating a frame, `held` the lanes of the wave whose frames
    /// retired, and `ages` the iterations each active frame has completed.
    fn step(
        &mut self,
        slots: Slots,
        ages: [usize; LANES],
        active: u8,
        held: u8,
        kernels: impl FnOnce(),
    ) {
        let span = self.span();
        self.before(slots, ages, active, held);
        // One callback pair per issued step in either span; the empty span
        // still executes both kernels before the syndrome.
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
    fn before(&mut self, _slots: Slots, _ages: [usize; LANES], _active: u8, _held: u8) {}
    fn after(&mut self) {}
    fn emitted(&mut self, _frame: usize) {}
    /// A syndrome scan that visited `visited` check rows; `terminal` marks
    /// a wave-end scan, of [`Schedule::FixedEnd`] or of a zero cap.
    fn syndrome(&mut self, _visited: usize, _terminal: bool) {}
}

impl Observe for () {}

/// Lane-steps of a call. With $S$ issued steps, $U$ active, $H$ held and $E$
/// empty lane-steps, $[`LANES`] S = U + H + E$. A held lane belongs to a fixed
/// wave whose frame retired; an empty lane holds no frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SlotCounts {
    pub steps: usize,
    pub active: usize,
    pub held: usize,
    pub empty: usize,
}

impl SlotCounts {
    fn count(&mut self, active: u8, held: u8) {
        let (active, held) = (active.count_ones() as usize, held.count_ones() as usize);
        self.steps += 1;
        self.active += active;
        self.held += held;
        self.empty += LANES - active - held;
    }
}

impl Observe for SlotCounts {
    fn before(&mut self, _slots: Slots, _ages: [usize; LANES], active: u8, held: u8) {
        self.count(active, held);
    }
}

/// The issued-step history, emissions and syndrome visits of a call. Each
/// step checks its masks and ages against the recorded history.
///
/// # Panics
///
/// The callbacks panic when a mask disagrees with the slots, an age with the
/// history, or a frame is emitted twice.
#[derive(Default)]
pub struct Trace {
    pub span: Span,
    pub history: Vec<Slots>,
    pub closed: usize,
    pub active_rows: Vec<usize>,
    pub terminal_rows: Vec<usize>,
    pub emitted_at: Vec<Option<usize>>,
    pub counts: SlotCounts,
}

impl Trace {
    /// An empty trace of a call on `frames` frames, bracketing `span`.
    #[must_use]
    pub fn new(span: Span, frames: usize) -> Self {
        Self {
            span,
            emitted_at: vec![None; frames],
            ..Self::default()
        }
    }

    /// The first difference from `reference` in history, emission ticks or
    /// syndrome visits.
    #[must_use]
    pub fn mismatch(&self, reference: &Self) -> Option<&'static str> {
        if self.history != reference.history || self.closed != reference.closed {
            Some("issued-step history differs")
        } else if self.emitted_at != reference.emitted_at {
            Some("emission ticks differ")
        } else if self.active_rows != reference.active_rows
            || self.terminal_rows != reference.terminal_rows
        {
            Some("syndrome visits differ")
        } else {
            None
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
    fn before(&mut self, slots: Slots, ages: [usize; LANES], active: u8, held: u8) {
        assert_ne!(active, 0);
        assert_eq!(active & held, 0);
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
        self.counts.count(active, held);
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

/// The slot history `schedule` gives frames with the outcomes `results`,
/// computed offline: each next frame takes the earliest free lane, ties to
/// the lower lane, and a fixed wave starts when all lanes are free. The
/// online schedules never consult it.
///
/// # Panics
///
/// Panics when two frames would share a lane-step.
#[must_use]
pub fn earliest_free(schedule: Schedule, results: &[DecodeIntoResult]) -> Vec<Slots> {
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
            Schedule::Fifo => (0..LANES).min_by_key(|&j| free[j]).expect("lanes"),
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

/// Transposed lane state of one packed decoder.
pub struct Lanes {
    layout: EdgeLayout,
    kernels: LdpcLaneFns,
    rule: LaneMinSumRule,
    cap: usize,
    channel: Vec<F32x8>,
    belief: Vec<F32x8>,
    outgoing: Vec<F32x8>,
    incoming: Vec<F32x8>,
    hard: Vec<u8>,
}

impl Lanes {
    /// State for flooding normalized min-sum with factor `alpha` on `code`,
    /// syndrome stopping and at most `cap` iterations per frame.
    ///
    /// # Errors
    ///
    /// Returns an error when the host lacks the eight-lane kernels.
    pub fn new(code: &LdpcCode, cap: usize, alpha: f32) -> Result<Self, String> {
        let layout = EdgeLayout::from_parity_check(code.tanner_matrix());
        Ok(Self {
            kernels: detect().ok_or("the packed worker requires the AVX2 lane kernels")?,
            rule: LaneMinSumRule::Normalized(alpha),
            cap,
            channel: vec![F32x8::ZERO; layout.n()],
            belief: vec![F32x8::ZERO; layout.n()],
            outgoing: vec![F32x8::ZERO; layout.edges()],
            incoming: vec![F32x8::ZERO; layout.edges()],
            hard: vec![0; layout.n()],
            layout,
        })
    }

    /// Loads the frames of the `reset` lanes. A full wave transposes at once,
    /// as `LdpcBatchDecoder` does; a partial reset leaves the other lanes'
    /// state intact.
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

    /// Lanes of `active` with an unsatisfied check, stopping once every
    /// active lane has failed, as the production syndrome test does.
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
        out.outcomes[frame] = DecodeIntoResult {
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

    /// Decodes `frames` into `out` under `schedule`.
    ///
    /// # Panics
    ///
    /// Panics when `out` or a frame is sized for another batch or code.
    pub fn decode(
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
            let mut active = if self.cap == 0 { 0 } else { occupied };
            while active != 0 {
                let held = if schedule == Schedule::Fifo {
                    0
                } else {
                    occupied & !active
                };
                let layout = &self.layout;
                let rule = self.rule;
                observer.step(slots, ages, active, held, || {
                    (self.kernels.check_step_fn)(
                        rule,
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
                    if failed & bit != 0 && ages[lane] < self.cap {
                        continue;
                    }
                    active &= !bit;
                    let frame = slots[lane].take().expect("an active lane holds a frame");
                    if schedule != Schedule::FixedEnd {
                        // This step's syndrome covers every retiring lane;
                        // freeze the output before the slot is reused.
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
            if schedule == Schedule::FixedEnd || self.cap == 0 {
                // Production keeps retired lanes to the wave's end.
                let failed = self.failing(occupied, observer, true);
                for (lane, &age) in ages[..size].iter().enumerate() {
                    self.emit(out, first + lane, lane, age, failed, observer);
                }
            }
        }
    }
}

/// A complete packed call: conversion of recorded `f32` values, frame
/// views, decoding of every codeword and extraction of `k` decisions per
/// frame, the stages of [`crate::batch::BatchWorker`]. A batch above
/// [`crate::batch::STACK_FRAMES`] frames allocates its views per call there
/// and here.
pub struct PackedWorker {
    lanes: Lanes,
    packed: Vec<Llr>,
    out: Output,
    decisions: Vec<u8>,
    k: usize,
}

impl PackedWorker {
    /// A worker for batches of `count` frames of `code`; see [`Lanes::new`].
    ///
    /// # Errors
    ///
    /// As [`Lanes::new`].
    pub fn new(code: &LdpcCode, count: usize, cap: usize, alpha: f32) -> Result<Self, String> {
        Ok(Self {
            lanes: Lanes::new(code, cap, alpha)?,
            packed: vec![Llr::zero(); count * code.n()],
            out: Output::new(count, 0),
            decisions: vec![0; count * code.k()],
            k: code.k(),
        })
    }

    /// Decodes the batch `llrs` under `schedule`.
    ///
    /// # Panics
    ///
    /// Panics when `llrs` holds another frame count than the worker's batch.
    pub fn call(&mut self, llrs: &[f32], schedule: Schedule, observer: &mut impl Observe) {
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

    /// Codewords and outcomes of the last call, without posteriors.
    #[must_use]
    pub fn output(&self) -> &Output {
        &self.out
    }

    /// Information-window decisions of the last call, `k` bytes per frame.
    #[must_use]
    pub fn decisions(&self) -> &[u8] {
        &self.decisions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{config, ArmPolicy};
    use crate::refill_cost::{check_schedule, Reference};
    use gf2_coding::ldpc::{BatchRoute, LaneBackend, LdpcDecoder};
    use gf2_coding::test_support::{ldpc_batch_code, ldpc_batch_frames};

    const CAP: usize = 50;

    fn avx2() -> bool {
        LaneBackend::detected() == LaneBackend::Avx2
    }

    #[test]
    fn a_partial_reset_replaces_only_the_assigned_lane() {
        if !avx2() {
            return;
        }
        let code = LdpcCode::from_edges(3, 5, &[(0, 0), (1, 1), (1, 2), (2, 2), (2, 3)]);
        let llrs: Vec<f32> = (0..(LANES + 1) * 5).map(|i| i as f32 - 7.5).collect();
        let frames = Llr::from_f32_slice(&llrs)
            .chunks_exact(code.n())
            .collect::<Vec<_>>();
        let mut lanes = Lanes::new(&code, CAP, 0.75).unwrap();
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
                let bit = if unchanged {
                    l % 2 == 0
                } else {
                    channel.hard_decision()
                };
                assert_eq!(lanes.hard[v] >> l & 1 != 0, bit);
            }
            for (edge, &var) in lanes.layout.check_edge_var().iter().enumerate() {
                let incoming = if unchanged { 1.25 } else { 0.0 };
                assert_eq!(lanes.incoming[edge].0[l], incoming);
                let expected = if unchanged {
                    -2.5
                } else {
                    lanes.channel[var as usize].0[l]
                };
                assert_eq!(lanes.outgoing[edge].0[l].to_bits(), expected.to_bits());
            }
        }
    }

    #[test]
    fn fifo_leaves_unfilled_slots_intact() {
        if !avx2() {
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
            let mut worker = PackedWorker::new(&code, count, CAP, 0.75).unwrap();
            worker.call(&llrs, Schedule::Fifo, &mut ());
            for (lane, value) in worker.lanes.channel[1].0.iter().enumerate() {
                let frame = if lane == 1 && count > LANES {
                    LANES
                } else {
                    lane
                };
                assert_eq!(*value, llrs[frame * 2 + 1], "lane {lane}");
            }
        }
    }

    #[test]
    fn slot_counts_separate_held_from_empty_lanes() {
        if !avx2() {
            return;
        }
        // One frame fails through the cap; the others pass on the first step.
        let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
        let count = LANES + 2;
        let mut llrs = (1..=count)
            .flat_map(|i| [1.0, i as f32])
            .collect::<Vec<_>>();
        llrs[0] = -1.0;
        let mut worker = PackedWorker::new(&code, count, CAP, 0.75).unwrap();
        let mut fixed = SlotCounts::default();
        worker.call(&llrs, Schedule::FixedRetire, &mut fixed);
        let mut fifo = SlotCounts::default();
        worker.call(&llrs, Schedule::Fifo, &mut fifo);
        // Fixed: a wave of CAP steps holding seven retired lanes after the
        // first, then a wave of one step with six empty lanes.
        assert_eq!(
            fixed,
            SlotCounts {
                steps: CAP + 1,
                active: LANES + CAP - 1 + 2,
                held: (LANES - 1) * (CAP - 1),
                empty: LANES - 2,
            }
        );
        // FIFO refills two lanes on the second step and drains to lane zero.
        assert_eq!(fifo.steps, CAP);
        assert_eq!((fifo.held, fifo.active), (0, LANES + CAP - 1 + 2));
        for counts in [fixed, fifo] {
            assert_eq!(
                LANES * counts.steps,
                counts.active + counts.held + counts.empty
            );
        }
    }

    /// Compares every schedule's words, outcomes and posteriors on `llrs` at
    /// `cap` with the production lane decoder, and runs [`check_schedule`] on
    /// the schedules that emit on retirement.
    fn assert_matches_production(
        code: &LdpcCode,
        llrs: &[f32],
        cap: usize,
    ) -> (Vec<DecodeIntoResult>, [(Schedule, Trace); 3]) {
        let route = BatchRoute::Lane(LaneBackend::Avx2);
        let frames = Llr::from_f32_slice(llrs)
            .chunks_exact(code.n())
            .collect::<Vec<_>>();
        let count = frames.len();
        let mut batch = route
            .build_decoder(code, config(0.75, true), cap, count)
            .unwrap();
        let mut production = Output::new(count, code.n());
        batch.decode_batch_with_posteriors(
            &frames,
            &mut production.words,
            &mut production.outcomes,
            &mut production.post,
        );
        assert_eq!(batch.last_wave_route(), Some(route));
        let reference = Reference::decode(code, llrs, cap, 0.75);
        assert_eq!(production.outcomes, reference.outcomes);
        let traces = [Schedule::FixedEnd, Schedule::FixedRetire, Schedule::Fifo].map(|schedule| {
            let context = format!("{schedule:?}, cap {cap}, {count} frames");
            let mut out = Output::new(count, code.n());
            let mut trace = Trace::new(Span::Kernels, count);
            Lanes::new(code, cap, 0.75)
                .unwrap()
                .decode(&frames, &mut out, schedule, &mut trace);
            assert_eq!(out.mismatch(&production), None, "{context}");
            if schedule != Schedule::FixedEnd {
                let mut worker = PackedWorker::new(code, count, cap, 0.75).unwrap();
                check_schedule(&mut worker, llrs, schedule, &reference).expect(&context);
                assert_eq!(worker.decisions(), reference.decisions, "{context}");
            }
            (schedule, trace)
        });
        (production.outcomes, traces)
    }

    #[test]
    fn a_zero_cap_matches_the_production_decoder_without_a_step() {
        if !avx2() {
            return;
        }
        // Odd frames pass the channel syndrome test and even frames fail it.
        let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
        for count in [1, LANES - 1, LANES, 2 * LANES + 1] {
            let llrs = (0..count)
                .flat_map(|i| [if i % 2 == 0 { -1.0 } else { 1.0 }, -2.0])
                .collect::<Vec<_>>();
            let (outcomes, traces) = assert_matches_production(&code, &llrs, 0);
            assert!(outcomes.iter().all(|o| o.iterations == 0));
            for (schedule, trace) in traces {
                assert!(trace.history.is_empty(), "{schedule:?} issues a step");
                assert!(trace.emitted_at.iter().all(|&tick| tick == Some(0)));
            }
        }
    }

    #[test]
    fn caps_one_and_two_match_the_production_decoder() {
        if !avx2() {
            return;
        }
        let code = ldpc_batch_code();
        let pool = ldpc_batch_frames();
        for cap in [1, 2] {
            let mut single = LdpcDecoder::with_config(code.clone(), config(0.75, true));
            let (converging, capped): (Vec<_>, Vec<_>) = pool
                .iter()
                .partition(|frame| single.decode_to_codeword(frame, cap).converged);
            assert!(!converging.is_empty() && !capped.is_empty(), "cap {cap}");
            for count in [1, LANES - 1, LANES, 2 * LANES + 1] {
                // Alternate the kinds; a single frame takes each kind in turn.
                let mut kinds = [0; 2];
                for first in 0..if count == 1 { 2 } else { 1 } {
                    let llrs = (first..first + count)
                        .flat_map(|i| {
                            let kind = if i % 2 == 0 { &converging } else { &capped };
                            kind[i / 2 % kind.len()].iter().map(|llr| llr.value())
                        })
                        .collect::<Vec<_>>();
                    let (outcomes, _) = assert_matches_production(&code, &llrs, cap);
                    for outcome in outcomes {
                        assert!(outcome.converged || outcome.iterations == cap);
                        kinds[usize::from(!outcome.converged)] += 1;
                    }
                }
                assert!(kinds[0] > 0 && kinds[1] > 0, "cap {cap}, {count} frames");
                println!(
                    "cap {cap}, {count} frames: {} converged, {} stopped unconverged",
                    kinds[0], kinds[1]
                );
            }
        }
    }
}

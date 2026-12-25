//! Within-SNR frame parallelism: the ChaCha20 stream of a point and its
//! per-frame seek ([`point_key`], [`frame_word_pos`], [`WorkerCtx`]), frame
//! dispatch across rayon workers ([`run_snr_point`],
//! [`map_indices_in_order`]), the error-target stop rule ([`StopRule`]) and
//! counter reduction in `worker_idx` order ([`WorkerCounters`],
//! [`ExtraCounters`]).

use std::num::NonZeroUsize;

use gf2_coding::simulation::{PointId, StreamKey, StreamScheme};
use gf2_core::compute::{for_each_partition, PartitionDispatch};
use rand::SeedableRng;
use rand_chacha::ChaCha20Rng;
use rayon::prelude::*;

use crate::EsN0Db;

/// Names the derivation of [`point_key`] and [`frame_word_pos`]. A change to
/// either changes the tag, which also invalidates stored checkpoints.
pub(crate) const STREAM_SCHEME: StreamScheme = StreamScheme::new(*b"gf2es-01");

/// ChaCha20 32-bit words reserved per frame: `2^20`.
///
/// The stride is in the unit of [`ChaCha20Rng::set_word_pos`] and
/// [`ChaCha20Rng::get_word_pos`]. It exceeds the largest per-frame draw of any
/// supported modulation, that of r1/2 QPSK Normal: 32400 symbols × 2 axes × 4
/// words per noise sample plus the BBFRAME fill, checked by
/// `tests::test_worst_case_frame_draw_under_stride`.
pub const FRAME_STRIDE: u128 = 1 << 20;

/// Headroom below [`FRAME_STRIDE`]: a frame draws at most
/// `FRAME_STRIDE - DEBUG_ASSERT_WORD_MARGIN` ChaCha20 32-bit words.
pub const DEBUG_ASSERT_WORD_MARGIN: u128 = 1024;

/// The ChaCha20 key of the sweep point `point` under the base seed `seed`.
///
/// The key holds both values, so two points of one seed have distinct keys
/// and share no stream position, whichever runs hold them. The other points
/// of a sweep do not enter it.
#[must_use]
pub fn point_key(seed: u64, point: PointId<EsN0Db>) -> StreamKey {
    StreamKey::new(STREAM_SCHEME, seed, point, 0)
}

/// The ChaCha20 word position at which frame `frame` of a point starts:
/// `frame * FRAME_STRIDE`.
///
/// Frames have disjoint words while each draws at most [`FRAME_STRIDE`] of
/// them and the index is below a limit of the generator. The position counter
/// of [`ChaCha20Rng`] has 68 bits, so on the host frame `g + 2^48` repeats the
/// words of frame `g`. The device generator takes a `u64` position and
/// panics from frame `2^44` on.
#[inline]
#[must_use]
pub fn frame_word_pos(frame: usize) -> u128 {
    frame as u128 * FRAME_STRIDE
}

/// The global indices worker `worker_idx` processes under the strided
/// partition of `indices` across `num_workers`.
///
/// Worker `w` of `W` takes `start + w`, `start + w + W`, `start + w + 2W`, …
/// below `end`, so workers `0..W` cover every index of `indices` exactly once.
/// A `worker_idx` at or above `num_workers` yields an empty iterator or a
/// subsequence that overlaps another worker's.
pub fn worker_index_partition(
    indices: std::ops::Range<u64>,
    worker_idx: usize,
    num_workers: NonZeroUsize,
) -> impl Iterator<Item = u64> + Clone {
    let start = indices.start.saturating_add(worker_idx as u64);
    (start..indices.end).step_by(num_workers.get())
}

/// Evaluates every global index of `indices` across `parallelism` workers and
/// returns the outcomes in global index order.
///
/// The range is split into contiguous partitions by
/// [`gf2_core::compute::for_each_partition`]. The result depends on `indices`
/// and `evaluate`, not on `parallelism`
/// (`tests::test_map_indices_in_order_is_byte_identical_across_worker_counts`),
/// provided `make_state`, called once per non-empty partition on the worker
/// that runs it, produces equivalent state on every call and no index's
/// outcome depends on the state left by another. A single worker runs the
/// range on the calling thread.
///
/// # Panics
///
/// Panics when `indices` is longer than `usize::MAX`.
///
/// # Complexity
///
/// `O(indices.len())` `evaluate` calls plus at most `parallelism`
/// `make_state` calls; all outcomes are held in memory at once.
pub fn map_indices_in_order<S, T, M, F>(
    indices: std::ops::Range<u64>,
    parallelism: NonZeroUsize,
    make_state: M,
    evaluate: F,
) -> Vec<T>
where
    M: Fn() -> S + Sync,
    F: Fn(u64, &mut S) -> T + Sync,
    T: Send,
{
    let len = usize::try_from(indices.end.saturating_sub(indices.start))
        .expect("dispatched index range must fit the host word size");
    let mut slots: Vec<Option<T>> = std::iter::repeat_with(|| None).take(len).collect();
    // The state stays on its worker's stack, so `S` need not be `Send`.
    let mut workers = vec![(); parallelism.get()];
    for_each_partition(
        PartitionDispatch::Pool,
        &mut slots,
        &mut workers,
        |(), items, slots| {
            let mut state = make_state();
            for (offset, slot) in items.zip(slots) {
                *slot = Some(evaluate(indices.start + offset as u64, &mut state));
            }
        },
    );
    slots
        .into_iter()
        .map(|slot| slot.expect("the partitions cover every dispatched index"))
        .collect()
}

/// Caller-defined per-frame counters carried by [`FrameOutcome::extra`] and
/// summed into [`WorkerCounters::extra`].
///
/// `()` carries none and costs nothing; `u64` carries one count and
/// `[u64; N]` carries `N`. A struct of several counters implements
/// [`accumulate`](Self::accumulate) as the field-wise sum.
///
/// # Contract
///
/// `accumulate` is associative and commutative, and `Default::default()` is
/// its identity. The partition of frames across workers, and so the grouping
/// and order in which per-frame values are combined, changes with the worker
/// count; under this contract the reduced counters do not. An implementation
/// that violates it, such as a floating-point sum or a "last value" field,
/// makes [`WorkerCounters::extra`] depend on the worker count. The provided
/// implementations satisfy the contract.
pub trait ExtraCounters: Clone + Default + Send {
    /// Adds `other` into `self`.
    fn accumulate(&mut self, other: &Self);
}

impl ExtraCounters for () {
    #[inline]
    fn accumulate(&mut self, (): &Self) {}
}

impl ExtraCounters for u64 {
    #[inline]
    fn accumulate(&mut self, other: &Self) {
        *self += other;
    }
}

impl<const N: usize> ExtraCounters for [u64; N]
where
    [u64; N]: Default,
{
    #[inline]
    fn accumulate(&mut self, other: &Self) {
        for (a, b) in self.iter_mut().zip(other) {
            *a += b;
        }
    }
}

/// Simulation counters, summed across workers by
/// [`reduce_in_worker_order`](WorkerCounters::reduce_in_worker_order).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerCounters<C = ()> {
    /// Frames simulated.
    pub frames: u64,
    /// Frames in error (decoded information bits ≠ transmitted ones).
    pub errors: u64,
    /// Sum of decoder iteration counts across the frames.
    pub total_iterations: u64,
    /// Sum of information bits across the frames.
    pub total_bits: u64,
    /// Sum of bit errors across the frames.
    pub total_bit_errors: u64,
    /// Sum of the frames' [`FrameOutcome::extra`] counters.
    pub extra: C,
}

impl<C: ExtraCounters> WorkerCounters<C> {
    /// Records one completed frame's built-in counts; `extra` is untouched.
    #[inline]
    pub fn record_frame(&mut self, errored: bool, iterations: u64, bits: u64, bit_errors: u64) {
        self.frames += 1;
        self.errors += u64::from(errored);
        self.total_iterations += iterations;
        self.total_bits += bits;
        self.total_bit_errors += bit_errors;
    }

    #[inline]
    fn record(&mut self, outcome: &FrameOutcome<C>) {
        self.record_frame(
            outcome.errored,
            outcome.iterations,
            outcome.info_bits,
            outcome.bit_errors,
        );
        self.extra.accumulate(&outcome.extra);
    }

    #[inline]
    fn add(&mut self, other: &WorkerCounters<C>) {
        self.frames += other.frames;
        self.errors += other.errors;
        self.total_iterations += other.total_iterations;
        self.total_bits += other.total_bits;
        self.total_bit_errors += other.total_bit_errors;
        self.extra.accumulate(&other.extra);
    }

    /// Reduces per-worker counters, indexed by `worker_idx`, into their
    /// field-wise sum, iterating in slice order.
    #[must_use]
    pub fn reduce_in_worker_order(workers: &[WorkerCounters<C>]) -> WorkerCounters<C> {
        let mut total = WorkerCounters::default();
        for w in workers {
            total.add(w);
        }
        total
    }

    /// Frame error rate (`errors / frames`), or `0.0` when no frames ran.
    #[must_use]
    pub fn fer(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.errors as f64 / self.frames as f64
        }
    }

    /// Mean decoder iterations per frame, or `0.0` when no frames ran.
    #[must_use]
    pub fn mean_iters(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.total_iterations as f64 / self.frames as f64
        }
    }
}

/// Per-worker simulation context: a [`ChaCha20Rng`] under the [`point_key`] of
/// one point, repositioned per frame by
/// [`reseek_to_frame`](Self::reseek_to_frame).
#[derive(Debug)]
pub struct WorkerCtx {
    rng: ChaCha20Rng,
}

impl WorkerCtx {
    /// Builds the context of the point `point` under the base seed `seed`, at
    /// word position 0.
    ///
    /// Call [`reseek_to_frame`](Self::reseek_to_frame) before each frame.
    #[must_use]
    pub fn new(seed: u64, point: PointId<EsN0Db>) -> Self {
        Self {
            rng: ChaCha20Rng::from_seed(point_key(seed, point).to_bytes()),
        }
    }

    /// Seeks the RNG to [`frame_word_pos`]`(frame)`.
    pub fn reseek_to_frame(&mut self, frame: usize) {
        self.rng.set_word_pos(frame_word_pos(frame));
    }

    /// Mutable access to the worker's [`ChaCha20Rng`] for channel noise draws.
    #[inline]
    pub fn rng_mut(&mut self) -> &mut ChaCha20Rng {
        &mut self.rng
    }

    /// The RNG's current absolute word position (ChaCha20 32-bit words).
    #[inline]
    #[must_use]
    pub fn current_word_pos(&self) -> u128 {
        self.rng.get_word_pos()
    }

    /// Debug-asserts that the RNG has advanced at most
    /// `FRAME_STRIDE - DEBUG_ASSERT_WORD_MARGIN` words past the start of frame
    /// `frame`'s region. No-op in release builds, where a longer draw
    /// continues into the words of the next frame.
    pub fn debug_assert_frame_budget(&self, frame: usize) {
        debug_assert!({
            let drawn = self
                .rng
                .get_word_pos()
                .saturating_sub(frame_word_pos(frame));
            drawn <= FRAME_STRIDE - DEBUG_ASSERT_WORD_MARGIN
        });
    }
}

/// Outcome of simulating a single frame, returned by the per-frame closure
/// passed to [`run_snr_point`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameOutcome<C = ()> {
    /// `true` if the frame is in error (any information-bit mismatch).
    pub errored: bool,
    /// Decoder iteration count for the frame.
    pub iterations: u64,
    /// Information bits compared for the frame.
    pub info_bits: u64,
    /// Information-bit errors for the frame.
    pub bit_errors: u64,
    /// The frame's caller-defined counters, summed into
    /// [`WorkerCounters::extra`].
    pub extra: C,
}

/// When the simulation of one SNR point stops.
///
/// The point is complete at the first check boundary where
/// [`is_met`](Self::is_met) holds: `max_frames` frames have run, or
/// `target_errors` (when non-zero) frame errors have accumulated. The check
/// boundaries are the multiples of `target_errors` frames and `max_frames`;
/// a frame holds at most one error, so no smaller frame count can reach the
/// target. A non-zero `heartbeat_every_frames` of the checkpointed sweep
/// ([`run_snr_point_checkpointed`](crate::snr_checkpoint::run_snr_point_checkpointed))
/// replaces `target_errors` as the boundary spacing. [`run_snr_point`] and the
/// checkpointed sweep both decide completion through this rule; they report
/// the same frames and counters when their boundaries coincide, that is when
/// the sweep's `heartbeat_every_frames` is zero or equals `target_errors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopRule {
    /// Frame cap of the point.
    pub max_frames: u64,
    /// Frame-error target of the point; zero runs all `max_frames` frames.
    pub target_errors: u64,
}

impl StopRule {
    /// Runs exactly `max_frames` frames.
    #[must_use]
    pub const fn frames(max_frames: u64) -> Self {
        Self {
            max_frames,
            target_errors: 0,
        }
    }

    /// Whether a point whose counters at a check boundary are `counters` is
    /// complete.
    #[must_use]
    pub fn is_met<C>(&self, counters: &WorkerCounters<C>) -> bool {
        counters.frames >= self.max_frames
            || (self.target_errors > 0 && counters.errors >= self.target_errors)
    }

    /// This rule with `max_frames` lowered to `frame_cap`, the largest frame
    /// count a runner's frame indices reach; a runner loops until the capped
    /// rule is met, so a cap above the host word size still terminates.
    pub(crate) fn capped(self, frame_cap: usize) -> Self {
        Self {
            max_frames: self
                .max_frames
                .min(u64::try_from(frame_cap).unwrap_or(u64::MAX)),
            ..self
        }
    }

    /// The check-boundary spacing in frames, independent of the worker count.
    pub(crate) fn check_interval(&self, heartbeat_every_frames: u64) -> usize {
        let interval = match (self.target_errors, heartbeat_every_frames) {
            (0, _) => self.max_frames,
            (target, 0) => target,
            (_, heartbeat) => heartbeat,
        };
        usize::try_from(interval.max(1)).unwrap_or(usize::MAX)
    }
}

/// Simulates one SNR point across `parallelism` rayon workers until `stop`
/// is met and returns the counters reduced in `worker_idx` order.
///
/// Before `sim_frame(g, ctx, state)` runs global frame `g`, the worker's RNG,
/// keyed by [`point_key`]`(seed, point)`, is reseeked to
/// [`frame_word_pos`]`(g)`. When `sim_frame`
/// draws all randomness from `ctx.rng_mut()` and `make_state` produces
/// equivalent state on every call, each [`FrameOutcome`] is a function of `g`,
/// and the stop decision is taken on the frame-ordered prefix at the
/// [`StopRule`] boundaries, so the frames counted and every counter,
/// [`WorkerCounters::extra`] included, do not depend on `parallelism`.
///
/// A dispatch runs several check intervals at once, as many as the error rate
/// observed so far predicts the target needs and at most as many as have
/// already run; frames past the stopping boundary are simulated and
/// discarded.
///
/// # Complexity
///
/// At most `2 * frames` `sim_frame` calls for a reported count of `frames`,
/// one `make_state` call per worker and dispatch, and
/// `O(log(frames / interval))` dispatches while no errors occur.
///
/// # Examples
///
/// A Hamming(7,4) BER simulation with hard decisions on BPSK that stops
/// at 50 frame errors and counts the frames whose channel errors the decoder
/// corrected:
///
/// ```
/// use std::num::NonZeroUsize;
/// use gf2_coding::simulation::count_bit_errors;
/// use gf2_coding::traits::block::BlockEncoder as _;
/// use gf2_coding::traits::HardDecisionDecoder as _;
/// use gf2_coding::{LinearBlockCode, SyndromeTableDecoder};
/// use gf2_core::BitVec;
/// use gf2_sim::parallel::{run_snr_point, FrameOutcome, StopRule};
/// use gf2_sim::EsN0Db;
/// use rand::Rng as _;
///
/// let code = LinearBlockCode::hamming(3);
/// let decoder = SyndromeTableDecoder::new(code.clone()).unwrap();
/// // Hard decisions on BPSK at this Es/N0 flip a bit with probability 0.05.
/// let es_n0_db = EsN0Db(1.313);
/// let crossover = 0.05;
/// let stop = StopRule { max_frames: 1_000_000, target_errors: 50 };
///
/// let simulate = |workers| {
///     let workers = NonZeroUsize::new(workers).unwrap();
///     run_snr_point(7, es_n0_db.into(), stop, workers, || (), |_g, ctx, ()| {
///         let rng = ctx.rng_mut();
///         let mut message = BitVec::zeros(code.k());
///         for i in 0..code.k() {
///             message.set(i, rng.random());
///         }
///         let mut received = code.encode(&message).unwrap();
///         let mut channel_errors = 0;
///         for i in 0..code.n() {
///             if rng.random_bool(crossover) {
///                 received.set(i, !received.get(i));
///                 channel_errors += 1;
///             }
///         }
///         let bit_errors = count_bit_errors(&message, &decoder.decode(&received)) as u64;
///         FrameOutcome {
///             errored: bit_errors > 0,
///             iterations: 1,
///             info_bits: code.k() as u64,
///             bit_errors,
///             extra: u64::from(channel_errors > 0 && bit_errors == 0),
///         }
///     })
/// };
///
/// let counters = simulate(4);
/// let ber = counters.total_bit_errors as f64 / counters.total_bits as f64;
/// println!("BER {ber:.3e}, FER {:.3e}, corrected frames {}", counters.fer(), counters.extra);
/// assert!(counters.errors >= 50 && counters.frames % 50 == 0);
/// assert_eq!(counters, simulate(1));
/// ```
pub fn run_snr_point<S, C, M, F>(
    seed: u64,
    point: PointId<EsN0Db>,
    stop: StopRule,
    parallelism: NonZeroUsize,
    make_state: M,
    sim_frame: F,
) -> WorkerCounters<C>
where
    C: ExtraCounters,
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> FrameOutcome<C> + Sync,
{
    run_until(
        seed,
        point,
        stop,
        usize::MAX,
        parallelism,
        make_state,
        sim_frame,
    )
}

/// [`run_snr_point`] with the frame cap lowered to `frame_cap`, the largest
/// frame count the host's frame indices reach.
fn run_until<S, C, M, F>(
    seed: u64,
    point: PointId<EsN0Db>,
    stop: StopRule,
    frame_cap: usize,
    parallelism: NonZeroUsize,
    make_state: M,
    sim_frame: F,
) -> WorkerCounters<C>
where
    C: ExtraCounters,
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> FrameOutcome<C> + Sync,
{
    let stop = stop.capped(frame_cap);
    let max_frames = usize::try_from(stop.max_frames).expect("the cap fits the host word size");
    let interval = stop.check_interval(0);
    let mut total = WorkerCounters::default();
    let mut intervals_done = 0_usize;
    while !stop.is_met(&total) {
        let start = usize::try_from(total.frames).expect("frame count fits the host word size");
        let end = start
            .saturating_add(
                dispatch_intervals(&stop, &total, intervals_done).saturating_mul(interval),
            )
            .min(max_frames);
        let run = try_run_intervals(
            seed,
            point,
            start..end,
            interval,
            parallelism,
            &make_state,
            |g, ctx, state| Ok::<_, std::convert::Infallible>(sim_frame(g, ctx, state)),
        )
        .unwrap_or_else(|never| match never {});
        for counters in &run.per_interval {
            total.add(counters);
            intervals_done += 1;
            if stop.is_met(&total) {
                break;
            }
        }
    }
    total
}

/// Check intervals of the next [`run_snr_point`] dispatch: those the observed
/// error rate predicts the target needs, clamped to `1..=max(intervals_done, 1)`
/// so a mispredicted dispatch at most doubles the frames run.
fn dispatch_intervals<C>(
    stop: &StopRule,
    total: &WorkerCounters<C>,
    intervals_done: usize,
) -> usize {
    let cap = intervals_done.max(1);
    if total.errors == 0 {
        return cap;
    }
    let remaining = u128::from(stop.target_errors.saturating_sub(total.errors));
    let predicted = (remaining * intervals_done as u128).div_ceil(u128::from(total.errors));
    usize::try_from(predicted)
        .unwrap_or(usize::MAX)
        .clamp(1, cap)
}

/// Per-worker breakdown of a [`run_snr_point_range`] dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnrPointRangeOutcome<C = ()> {
    /// The `worker_idx`-ordered aggregate counters over the dispatched range.
    pub counters: WorkerCounters<C>,
    /// Frames each worker simulated in this dispatch, indexed by `worker_idx`.
    pub per_worker_frames: Vec<u64>,
}

/// Runs the global-frame sub-range `frames` of an SNR point across
/// `parallelism` rayon workers, with no stop rule.
///
/// The per-frame seek is that of [`run_snr_point`], so the aggregate over a
/// frame set is the same whether it runs as one `0..N` dispatch or as `0..M`
/// then `M..N`, as the example checks.
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
/// use gf2_sim::parallel::{run_snr_point_range, FrameOutcome};
/// use gf2_sim::EsN0Db;
/// use rand::Rng;
///
/// let sim = |_g: usize, ctx: &mut gf2_sim::parallel::WorkerCtx, _s: &mut ()| {
///     let x: u64 = ctx.rng_mut().random();
///     FrameOutcome { errored: x & 1 == 1, iterations: 1, info_bits: 8, bit_errors: x & 1, extra: () }
/// };
/// let point = EsN0Db(2.0).into();
/// // Whole range in one dispatch.
/// let whole = run_snr_point_range(5, point, 0..40, NonZeroUsize::new(4).unwrap(), || (), sim);
/// // Same range split into two chunks, summed.
/// let a = run_snr_point_range(5, point, 0..17, NonZeroUsize::new(4).unwrap(), || (), sim);
/// let b = run_snr_point_range(5, point, 17..40, NonZeroUsize::new(4).unwrap(), || (), sim);
/// let mut summed = a.counters;
/// summed = gf2_sim::parallel::WorkerCounters::reduce_in_worker_order(&[summed, b.counters]);
/// assert_eq!(whole.counters, summed);
/// ```
pub fn run_snr_point_range<S, C, M, F>(
    seed: u64,
    point: PointId<EsN0Db>,
    frames: std::ops::Range<usize>,
    parallelism: NonZeroUsize,
    make_state: M,
    sim_frame: F,
) -> SnrPointRangeOutcome<C>
where
    C: ExtraCounters,
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> FrameOutcome<C> + Sync,
{
    try_run_snr_point_range(
        seed,
        point,
        frames,
        parallelism,
        make_state,
        |g, ctx, state| Ok::<_, std::convert::Infallible>(sim_frame(g, ctx, state)),
    )
    .unwrap_or_else(|never| match never {})
}

pub(crate) fn try_run_snr_point_range<S, C, M, F, E>(
    seed: u64,
    point: PointId<EsN0Db>,
    frames: std::ops::Range<usize>,
    parallelism: NonZeroUsize,
    make_state: M,
    sim_frame: F,
) -> Result<SnrPointRangeOutcome<C>, E>
where
    C: ExtraCounters,
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> Result<FrameOutcome<C>, E> + Sync,
    E: Send,
{
    let interval = frames.len().max(1);
    let run = try_run_intervals(
        seed,
        point,
        frames,
        interval,
        parallelism,
        make_state,
        sim_frame,
    )?;
    Ok(SnrPointRangeOutcome {
        counters: run.per_interval.into_iter().next().unwrap_or_default(),
        per_worker_frames: run.per_worker_frames,
    })
}

struct IntervalRun<C> {
    /// Counters of each `interval`-frame slice of the range, in frame order.
    per_interval: Vec<WorkerCounters<C>>,
    per_worker_frames: Vec<u64>,
}

/// Runs `frames`, whose start is a multiple of `interval`, and tallies each
/// `interval`-frame slice separately, reduced in `worker_idx` order.
fn try_run_intervals<S, C, M, F, E>(
    seed: u64,
    point: PointId<EsN0Db>,
    frames: std::ops::Range<usize>,
    interval: usize,
    parallelism: NonZeroUsize,
    make_state: M,
    sim_frame: F,
) -> Result<IntervalRun<C>, E>
where
    C: ExtraCounters,
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> Result<FrameOutcome<C>, E> + Sync,
    E: Send,
{
    let start = frames.start;
    let intervals = frames.len().div_ceil(interval);

    let per_worker = (0..parallelism.get())
        .into_par_iter()
        .map(|worker_idx| {
            let mut indices =
                worker_index_partition(start as u64..frames.end as u64, worker_idx, parallelism)
                    .peekable();
            if indices.peek().is_none() {
                return Ok((Vec::new(), 0));
            }
            // The seek is keyed on the global frame index; `worker_idx` only
            // selects which frames run here.
            let mut ctx = WorkerCtx::new(seed, point);
            let mut state = make_state();
            let mut tallies = vec![WorkerCounters::<C>::default(); intervals];

            let mut frames_done = 0;
            for g in indices {
                let g = usize::try_from(g).expect("frame index fits the host word size");
                ctx.reseek_to_frame(g);
                let outcome = sim_frame(g, &mut ctx, &mut state)?;
                ctx.debug_assert_frame_budget(g);
                tallies[(g - start) / interval].record(&outcome);
                frames_done += 1;
            }
            Ok((tallies, frames_done))
        })
        .collect::<Result<Vec<_>, E>>()?;

    let per_interval = (0..intervals)
        .map(|i| {
            let mut total = WorkerCounters::default();
            for (tallies, _) in &per_worker {
                if let Some(counters) = tallies.get(i) {
                    total.add(counters);
                }
            }
            total
        })
        .collect();
    Ok(IntervalRun {
        per_interval,
        per_worker_frames: per_worker.into_iter().map(|(_, n)| n).collect(),
    })
}

/// [`run_snr_point`] for per-frame kernels without per-worker mutable state.
pub fn run_snr_point_stateless<C, F>(
    seed: u64,
    point: PointId<EsN0Db>,
    stop: StopRule,
    parallelism: NonZeroUsize,
    sim_frame: &F,
) -> WorkerCounters<C>
where
    C: ExtraCounters,
    F: Fn(usize, &mut WorkerCtx) -> FrameOutcome<C> + Sync,
{
    run_snr_point(
        seed,
        point,
        stop,
        parallelism,
        || (),
        |g, ctx, ()| sim_frame(g, ctx),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    const POINT: EsN0Db = EsN0Db(2.5);

    #[test]
    fn test_frame_word_pos_strides_frames() {
        assert_eq!(FRAME_STRIDE, 1 << 20);
        for (frame, position) in [(0, 0), (1, 1 << 20), (65, 65 << 20), (1 << 44, 1 << 64)] {
            assert_eq!(frame_word_pos(frame), position);
        }
    }

    #[test]
    fn test_host_frame_index_wraps_at_two_to_the_48() {
        let word = |frame| {
            let mut ctx = WorkerCtx::new(7, POINT.into());
            ctx.reseek_to_frame(frame);
            ctx.rng_mut().random::<u64>()
        };
        assert_eq!(word((1 << 48) + 3), word(3));
        assert_ne!(word((1 << 48) - 1), word(3));
    }

    #[test]
    fn test_point_key_layout() {
        let mut expected = [0; 32];
        expected[..8].copy_from_slice(&0x0123_4567_89AB_CDEF_u64.to_le_bytes());
        expected[8..16].copy_from_slice(&2.5_f64.to_bits().to_le_bytes());
        expected[24..].copy_from_slice(b"gf2es-01");
        let key = |seed, db| point_key(seed, EsN0Db(db).into()).to_bytes();
        assert_eq!(key(0x0123_4567_89AB_CDEF, 2.5), expected);
        assert_ne!(key(1, 2.5), key(2, 2.5));
        assert_ne!(key(1, 2.5), key(1, 2.5_f64.next_up()));
        assert_eq!(key(1, -0.0), key(1, 0.0));
    }

    #[test]
    fn test_reduce_in_worker_order_sums_all_fields() {
        let workers = [
            WorkerCounters {
                frames: 10,
                errors: 1,
                total_iterations: 50,
                total_bits: 1000,
                total_bit_errors: 3,
                extra: [1, 0],
            },
            WorkerCounters {
                frames: 5,
                errors: 2,
                total_iterations: 25,
                total_bits: 500,
                total_bit_errors: 7,
                extra: [2, 5],
            },
        ];
        let total = WorkerCounters::reduce_in_worker_order(&workers);
        assert_eq!(total.frames, 15);
        assert_eq!(total.errors, 3);
        assert_eq!(total.total_iterations, 75);
        assert_eq!(total.total_bits, 1500);
        assert_eq!(total.total_bit_errors, 10);
        assert_eq!(total.extra, [3, 5]);
    }

    #[test]
    fn test_reduce_empty_is_zero() {
        let total = WorkerCounters::<()>::reduce_in_worker_order(&[]);
        assert_eq!(total, WorkerCounters::default());
    }

    #[test]
    fn test_fer_and_mean_iters_ratios() {
        let c = WorkerCounters {
            frames: 4,
            errors: 1,
            total_iterations: 8,
            total_bits: 0,
            total_bit_errors: 0,
            extra: (),
        };
        assert!((c.fer() - 0.25).abs() < 1e-12);
        assert!((c.mean_iters() - 2.0).abs() < 1e-12);
        assert_eq!(WorkerCounters::<()>::default().fer(), 0.0);
        assert_eq!(WorkerCounters::<()>::default().mean_iters(), 0.0);
    }

    #[test]
    fn test_worker_ctx_reseek_is_deterministic() {
        let mut a = WorkerCtx::new(123, POINT.into());
        let mut b = WorkerCtx::new(123, POINT.into());
        a.reseek_to_frame(5);
        b.reseek_to_frame(5);
        for _ in 0..16 {
            let xa: u64 = a.rng_mut().random();
            let xb: u64 = b.rng_mut().random();
            assert_eq!(xa, xb);
        }
    }

    #[test]
    fn test_distinct_frames_use_distinct_streams() {
        let mut ctx = WorkerCtx::new(7, POINT.into());
        ctx.reseek_to_frame(0);
        let f0: u64 = ctx.rng_mut().random();
        ctx.reseek_to_frame(1);
        let f1: u64 = ctx.rng_mut().random();
        assert_ne!(f0, f1, "different frames must seek to different regions");
    }

    #[test]
    fn test_run_snr_point_byte_identical_smoke() {
        let sim = |_g: usize, ctx: &mut WorkerCtx| {
            let u1: f64 = ctx.rng_mut().random();
            let u2: f64 = ctx.rng_mut().random();
            let errored = (u1 + u2) > 1.0;
            FrameOutcome {
                errored,
                iterations: if errored { 50 } else { 1 },
                info_bits: 32,
                bit_errors: u64::from(errored),
                extra: (),
            }
        };

        let stop = StopRule::frames(40);
        let one = run_snr_point_stateless(
            0xABCD,
            POINT.into(),
            stop,
            NonZeroUsize::new(1).unwrap(),
            &sim,
        );
        let two = run_snr_point_stateless(
            0xABCD,
            POINT.into(),
            stop,
            NonZeroUsize::new(2).unwrap(),
            &sim,
        );
        assert_eq!(one, two);
        assert_eq!(one.frames, 40);
    }

    #[test]
    fn test_worker_index_partition_covers_the_range_exactly_once() {
        let range = 7_u64..40;
        for workers in [1_usize, 2, 3, 8, 24, 64] {
            let parallelism = NonZeroUsize::new(workers).unwrap();
            let mut covered: Vec<u64> = (0..workers)
                .flat_map(|w| worker_index_partition(range.clone(), w, parallelism))
                .collect();
            covered.sort_unstable();
            assert_eq!(
                covered,
                range.clone().collect::<Vec<_>>(),
                "{workers} workers must cover the range exactly once"
            );
        }
    }

    #[test]
    fn test_worker_index_partition_is_empty_past_the_range() {
        let one = NonZeroUsize::new(1).unwrap();
        assert_eq!(worker_index_partition(5..5, 0, one).count(), 0);
        // A worker index beyond the range start yields nothing rather than
        // wrapping the addition.
        let big = NonZeroUsize::new(8).unwrap();
        assert_eq!(worker_index_partition(0..3, 5, big).count(), 0);
    }

    #[test]
    fn test_map_indices_in_order_is_byte_identical_across_worker_counts() {
        let evaluate = |index: u64, _state: &mut ()| index.wrapping_mul(0x9E37_79B9);
        let reference = map_indices_in_order(0..97, NonZeroUsize::new(1).unwrap(), || (), evaluate);
        for workers in [2_usize, 3, 8, 24, 64, 128] {
            let observed =
                map_indices_in_order(0..97, NonZeroUsize::new(workers).unwrap(), || (), evaluate);
            assert_eq!(observed, reference, "{workers} workers must agree");
        }
        assert_eq!(reference.len(), 97);
        assert_eq!(reference[3], 3_u64.wrapping_mul(0x9E37_79B9));
    }

    #[test]
    fn test_map_indices_in_order_builds_one_state_per_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let factory_calls = AtomicUsize::new(0);
        let outcomes = map_indices_in_order(
            0..20,
            NonZeroUsize::new(4).unwrap(),
            || {
                factory_calls.fetch_add(1, Ordering::Relaxed);
                0_u64
            },
            |index, seen| {
                *seen += 1;
                index
            },
        );
        assert_eq!(outcomes, (0..20).collect::<Vec<_>>());
        assert_eq!(factory_calls.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn test_map_indices_in_order_builds_no_state_beyond_the_range() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        for (indices, expected_states) in [(10_u64..13, 3), (5_u64..5, 0)] {
            let factory_calls = AtomicUsize::new(0);
            let outcomes = map_indices_in_order(
                indices.clone(),
                NonZeroUsize::new(8).unwrap(),
                || factory_calls.fetch_add(1, Ordering::Relaxed),
                |index, _| index,
            );
            assert_eq!(outcomes, indices.collect::<Vec<_>>());
            assert_eq!(factory_calls.load(Ordering::Relaxed), expected_states);
        }
    }

    #[test]
    fn test_per_worker_state_factory_runs_once_per_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let factory_calls = AtomicUsize::new(0);
        let counters = run_snr_point(
            1,
            POINT.into(),
            StopRule::frames(20),
            NonZeroUsize::new(4).unwrap(),
            || {
                factory_calls.fetch_add(1, Ordering::Relaxed);
                0u64
            },
            |_g, ctx, acc| {
                let x: u64 = ctx.rng_mut().random();
                *acc = acc.wrapping_add(x);
                FrameOutcome {
                    errored: false,
                    iterations: 1,
                    info_bits: 1,
                    bit_errors: 0,
                    extra: (),
                }
            },
        );
        assert_eq!(counters.frames, 20);
        assert_eq!(factory_calls.load(Ordering::Relaxed), 4);
    }

    /// A frame errs with probability about 1/8; `extra` counts the frames
    /// whose low byte is zero.
    fn stop_rule_frame(_g: usize, ctx: &mut WorkerCtx, _s: &mut ()) -> FrameOutcome<u64> {
        let x: u64 = ctx.rng_mut().random();
        let errored = x.is_multiple_of(8);
        FrameOutcome {
            errored,
            iterations: 1 + (x >> 60),
            info_bits: 16,
            bit_errors: if errored { 1 + (x >> 61) } else { 0 },
            extra: u64::from(x & 0xFF == 0),
        }
    }

    /// The counters of the shortest frame prefix `0..b`, with `b` a check
    /// boundary of `stop`, at which `stop` is met, frame by frame.
    fn sequential_stop_reference(seed: u64, stop: StopRule) -> WorkerCounters<u64> {
        let interval = stop.check_interval(0) as u64;
        let mut total = WorkerCounters::default();
        let mut ctx = WorkerCtx::new(seed, POINT.into());
        loop {
            let at_boundary = total.frames % interval == 0 || total.frames >= stop.max_frames;
            if at_boundary && stop.is_met(&total) {
                break;
            }
            let g = total.frames as usize;
            ctx.reseek_to_frame(g);
            total.record(&stop_rule_frame(g, &mut ctx, &mut ()));
        }
        total
    }

    #[test]
    fn test_stop_rule_run_matches_the_sequential_reference_at_every_worker_count() {
        for target_errors in [1_u64, 7, 40] {
            let stop = StopRule {
                max_frames: 100_000,
                target_errors,
            };
            let reference = sequential_stop_reference(31, stop);
            assert!(reference.errors >= target_errors);
            assert_eq!(reference.frames % target_errors, 0);
            assert!(reference.frames < stop.max_frames);
            for workers in 1..=4 {
                let observed = run_snr_point(
                    31,
                    POINT.into(),
                    stop,
                    NonZeroUsize::new(workers).unwrap(),
                    || (),
                    stop_rule_frame,
                );
                assert_eq!(
                    observed, reference,
                    "target {target_errors}, {workers} workers"
                );
            }
        }
    }

    #[test]
    fn test_stop_rule_is_bounded_by_max_frames() {
        for max_frames in [0_u64, 1, 63, 64, 65] {
            let stop = StopRule {
                max_frames,
                target_errors: 1_000,
            };
            let reference = sequential_stop_reference(5, stop);
            assert_eq!(reference.frames, max_frames);
            for workers in 1..=4 {
                let observed = run_snr_point(
                    5,
                    POINT.into(),
                    stop,
                    NonZeroUsize::new(workers).unwrap(),
                    || (),
                    stop_rule_frame,
                );
                assert_eq!(observed, reference, "max {max_frames}, {workers} workers");
            }
        }
    }

    #[test]
    fn test_capped_lowers_only_a_cap_above_the_frame_cap() {
        let rule = |max_frames| StopRule {
            max_frames,
            target_errors: 7,
        };
        assert_eq!(rule(u64::MAX).capped(65), rule(65));
        assert_eq!(rule(64).capped(65), rule(64));
        assert_eq!(rule(65).capped(65), rule(65));
        assert_eq!(rule(0).capped(usize::MAX), rule(0));
    }

    #[test]
    fn test_stop_rule_terminates_at_the_host_frame_cap() {
        for target_errors in [0_u64, u64::MAX] {
            let stop = StopRule {
                max_frames: u64::MAX,
                target_errors,
            };
            let reference = run_snr_point(
                3,
                POINT.into(),
                StopRule::frames(65),
                NonZeroUsize::new(2).unwrap(),
                || (),
                stop_rule_frame,
            );
            for workers in 1..=4 {
                let observed = run_until(
                    3,
                    POINT.into(),
                    stop,
                    65,
                    NonZeroUsize::new(workers).unwrap(),
                    || (),
                    stop_rule_frame,
                );
                assert_eq!(
                    observed, reference,
                    "target {target_errors}, {workers} workers"
                );
            }
        }
    }

    #[test]
    fn test_stop_rule_without_target_runs_every_frame() {
        let stop = StopRule::frames(65);
        let whole = run_snr_point_range(
            9,
            POINT.into(),
            0..65,
            NonZeroUsize::new(3).unwrap(),
            || (),
            stop_rule_frame,
        );
        let observed = run_snr_point(
            9,
            POINT.into(),
            stop,
            NonZeroUsize::new(3).unwrap(),
            || (),
            stop_rule_frame,
        );
        assert_eq!(observed, whole.counters);
        assert_eq!(observed.frames, 65);
    }

    #[test]
    fn test_dispatch_intervals_follow_the_observed_error_rate() {
        let stop = StopRule {
            max_frames: u64::MAX,
            target_errors: 100,
        };
        let at = |errors, intervals_done| {
            let total = WorkerCounters::<()> {
                errors,
                ..WorkerCounters::default()
            };
            dispatch_intervals(&stop, &total, intervals_done)
        };
        assert_eq!(at(0, 0), 1);
        assert_eq!(at(0, 8), 8, "no errors yet: double the frames run");
        assert_eq!(at(10, 8), 8, "the prediction of 72 is capped at doubling");
        assert_eq!(at(50, 200), 200);
        assert_eq!(at(80, 200), 50);
        assert_eq!(at(99, 99), 1);
    }

    fn measure_frame_word_draw(
        rate: gf2_coding::CodeRate,
        modulation: gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation,
    ) -> u128 {
        use crate::frame_sim::DvbT2BicmFrameSim;
        use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
        use gf2_coding::modem::DemapMethod;

        // The noise draw count does not depend on SNR.
        let sim = DvbT2BicmFrameSim::new(
            rate,
            modulation,
            crate::EsN0Db(12.0),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            DemapMethod::ExactLogMap,
        )
        .unwrap();
        let mut ctx = WorkerCtx::new(1, POINT.into());
        ctx.reseek_to_frame(0);
        let start = ctx.current_word_pos();
        let _ = sim.simulate_frame(&mut ctx);
        ctx.current_word_pos() - start
    }

    #[test]
    fn test_worst_case_frame_draw_under_stride() {
        use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
        use gf2_coding::CodeRate;

        let mods = [
            ("QPSK", DvbT2Modulation::Qpsk),
            ("16-QAM", DvbT2Modulation::Qam16),
            ("64-QAM", DvbT2Modulation::Qam64),
        ];
        let draws: Vec<(&str, u128)> = mods
            .iter()
            .map(|&(name, m)| (name, measure_frame_word_draw(CodeRate::Rate1_2, m)))
            .collect();

        for (name, d) in &draws {
            eprintln!(
                "per-frame ChaCha20 32-bit-word draw: {name} Normal = {d} \
                 (headroom {:.2}x)",
                FRAME_STRIDE as f64 / *d as f64
            );
        }

        let qpsk = draws[0].1;
        let qam16 = draws[1].1;
        let qam64 = draws[2].1;

        assert!(
            qpsk > qam16 && qam16 > qam64,
            "expected draw order QPSK > 16-QAM > 64-QAM (fewer bits/symbol ⇒ \
             more symbols); got qpsk={qpsk} 16qam={qam16} 64qam={qam64}"
        );

        let worst = draws.iter().map(|&(_, d)| d).max().expect("non-empty");
        assert_eq!(worst, qpsk, "QPSK must be the maximum draw");

        // 64800 noise samples × 4 words + ~1008 BBFRAME words ≈ 260 208.
        assert!(
            (250_000..=270_000).contains(&qpsk),
            "QPSK Normal per-frame draw {qpsk} outside the expected ~260 208-word \
             band"
        );

        let budget = FRAME_STRIDE - DEBUG_ASSERT_WORD_MARGIN;
        assert!(
            worst < budget,
            "worst-case per-frame draw {worst} (QPSK) must be < FRAME_STRIDE - \
             margin = {budget} (FRAME_STRIDE = {FRAME_STRIDE}); raise FRAME_STRIDE"
        );

        assert!(
            (worst as f64) * 3.0 <= FRAME_STRIDE as f64,
            "headroom factor < 3x: worst draw {worst} vs FRAME_STRIDE {FRAME_STRIDE}"
        );
    }
}

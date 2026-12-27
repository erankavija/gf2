//! Layered quantized min-sum decoding. Each layer is a set of checks sharing
//! no variable, updated at once with one SIMD lane per check; the rules are
//! in `docs/reference/ldpc-decoder-numerical-contract.md`.

use super::flooding_profile::FloodingProfile;
use super::nr_5g::FILLER_LLR;
use super::{DecodeIntoResult, LaneBackend, LdpcCode, QuasiCyclicLdpc};
use crate::llr::Llr;
use gf2_core::BitVec;
pub use gf2_kernels_simd::ldpc_layered::LayeredRule;
use gf2_kernels_simd::ldpc_layered::{LayerKernel, LayerParams, LAYER_LANES, LAYER_SATURATION};
use gf2_kernels_simd::ldpc_signs::{pack_signs_portable, PackSignsFn};

/// Quantization and update rules of a [`LayeredDecoder`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayeredConfig {
    params: LayerParams,
    channel_scale: f32,
    channel_limit: u8,
    early_termination: bool,
    llr_scale: f32,
    cap_guard: bool,
    guard_multiple: f32,
}

// Per-lane sums and counts over fixed 16-value blocks vectorize; the
// tail is padded with zeros, which do not count.
fn add_magnitudes(sums: &mut [f32; 16], counts: &mut [u32; 16], block: &[Llr; 16]) {
    for lane in 0..16 {
        // A magnitude counts when its bits lie in 1..=f32::MAX: finite
        // and nonzero. Masking in integers keeps the loop branch-free;
        // adding zero leaves a sum of magnitudes unchanged.
        let bits = block[lane].value().to_bits() & 0x7fff_ffff;
        let counted = bits.wrapping_sub(1) < f32::MAX.to_bits();
        sums[lane] += f32::from_bits(bits & 0u32.wrapping_sub(u32::from(counted)));
        counts[lane] += u32::from(counted);
    }
}

fn magnitude_count(counts: [u32; 16]) -> usize {
    counts.into_iter().map(|c| c as usize).sum()
}

fn finish_magnitudes(sums: &mut [f32; 16], counts: [u32; 16], remainder: &[Llr]) -> usize {
    let count = magnitude_count(counts);
    if remainder.is_empty() {
        return count;
    }
    let mut tail = [Llr::zero(); 16];
    tail[..remainder.len()].copy_from_slice(remainder);
    let mut tail_counts = [0; 16];
    add_magnitudes(sums, &mut tail_counts, &tail);
    count + magnitude_count(tail_counts)
}

impl LayeredConfig {
    /// The default multiple of the frame's mean channel magnitude `m`, the
    /// sample mean of `|L|` over finite nonzero LLRs, that the cap guard of
    /// [`Self::frame_scale`] keeps the channel limit at. A consistent Gaussian
    /// LLR, mean `μ` and variance `2μ` as BPSK over AWGN gives, is symmetric
    /// about `μ`, so its share above `2μ` equals its share below 0. The
    /// frame mean `m` estimates `E|L| = μ(1 - 2Q(√(μ/2))) + 2√(μ/π)e^(-μ/4)`,
    /// which exceeds `μ` by twice the mean negative part, `2E[max(-L, 0)]`,
    /// and tends to `μ` as sign errors vanish (`E|L|/μ` is 1.05 at `μ = 4`),
    /// so at a limit of `2m` the guard saturates somewhat fewer inputs than
    /// the channel flips. The symmetry is exact for BPSK and QPSK over AWGN
    /// and approximate for higher-order constellations. The DVB-T2 rate 3/4
    /// to 5/6 waterfalls, where the fixed scale saturates most inputs, are an
    /// example.
    pub const DEFAULT_GUARD_MULTIPLE: f32 = 2.0;

    /// A channel LLR `x` quantizes to `round(x * s)` bounded by
    /// ±`channel_limit`, where the frame scale `s` of
    /// [`Self::frame_scale`] is `channel_scale` for natural-log LLRs, lowered
    /// by the cap guard on frames of large mean magnitude; check messages are
    /// bounded by ±`message_limit`. The guard multiple is
    /// [`Self::DEFAULT_GUARD_MULTIPLE`]; [`Self::with_guard_multiple`] sets
    /// another.
    ///
    /// # Panics
    ///
    /// Panics if `channel_scale` is not finite and positive, `channel_limit`
    /// is outside `1..=127`, `message_limit` is outside `1..=126`, or the rule's parameter is
    /// outside the domain stated by [`LayeredRule`].
    #[must_use]
    pub fn new(
        rule: LayeredRule,
        channel_scale: f32,
        channel_limit: u8,
        message_limit: u8,
        early_termination: bool,
    ) -> Self {
        assert!(
            channel_scale.is_finite() && channel_scale > 0.0,
            "channel scale must be finite and positive"
        );
        assert!(
            (1..=127).contains(&channel_limit),
            "channel limit must be in 1..=127"
        );
        Self {
            params: LayerParams::new(rule, message_limit),
            channel_scale,
            channel_limit,
            early_termination,
            llr_scale: 1.0,
            cap_guard: true,
            guard_multiple: Self::DEFAULT_GUARD_MULTIPLE,
        }
    }

    /// States that the input LLRs are `llr_scale` times natural-log, as
    /// `y/σ²` inputs over BPSK AWGN are with `llr_scale` 0.5; the base frame
    /// scale becomes `channel_scale / llr_scale`.
    ///
    /// # Panics
    ///
    /// Panics if `llr_scale` is not finite and positive.
    #[must_use]
    pub fn with_llr_scale(self, llr_scale: f32) -> Self {
        assert!(
            llr_scale.is_finite() && llr_scale > 0.0,
            "LLR scale must be finite and positive"
        );
        Self { llr_scale, ..self }
    }

    /// Sets the multiple of a frame's mean channel magnitude that the cap
    /// guard of [`Self::frame_scale`] keeps the channel limit at.
    ///
    /// # Panics
    ///
    /// Panics if `multiple` is not finite and positive.
    #[must_use]
    pub fn with_guard_multiple(self, multiple: f32) -> Self {
        assert!(
            multiple.is_finite() && multiple > 0.0,
            "guard multiple must be finite and positive"
        );
        Self {
            guard_multiple: multiple,
            ..self
        }
    }

    /// Turns the cap guard off: every frame quantizes at the base scale.
    #[must_use]
    pub fn with_fixed_scale(self) -> Self {
        Self {
            cap_guard: false,
            ..self
        }
    }

    /// The 5G NR setting: normalized min-sum at 6/8, scale 4, channel limit
    /// 23, message limit 24, early termination, and the cap guard at
    /// [`Self::DEFAULT_GUARD_MULTIPLE`].
    ///
    /// The normalization factor is tuned per code family; this one and
    /// [`Self::dvb_t2`]'s were chosen on frame error rate under
    /// `experiments/aff3ct-ldpc-gaps/src/bin/layered_fer.rs`. NR base graph 1 has
    /// columns of degree up to 30 whose beliefs saturate, and each check
    /// turning against one removes twice the message limit, so the bound
    /// of 127 must hold several messages: with message limit 40 the decoder
    /// leaves decoded NR codewords at high SNR, and with 31 it keeps an
    /// error floor. The message limit exceeds the channel limit so that one
    /// check can overrule the channel on a degree-2 parity bit.
    ///
    /// The scale is chosen for natural-log channel LLRs, `2y/σ²` for BPSK
    /// over AWGN, which gf2's demappers produce; [`Self::with_llr_scale`]
    /// states another convention.
    #[must_use]
    pub fn nr_5g() -> Self {
        Self::new(LayeredRule::Normalized { eighths: 6 }, 4.0, 23, 24, true)
    }

    /// The DVB-T2 setting: normalized min-sum at 7/8, scale 4, channel
    /// limit 31, message limit 40, early termination, and the cap guard at
    /// [`Self::DEFAULT_GUARD_MULTIPLE`], for natural-log channel LLRs as in
    /// [`Self::nr_5g`]. DVB-T2 columns have degree at most 13,
    /// which leaves this message limit stable. At the waterfalls of rates 3/4
    /// to 5/6 the mean channel magnitude nears the cap of 7.75 this scale
    /// gives, where the cap guard of [`Self::frame_scale`] lowers the scale.
    #[must_use]
    pub fn dvb_t2() -> Self {
        Self::new(LayeredRule::Normalized { eighths: 7 }, 4.0, 31, 40, true)
    }

    /// Selects the [5G NR](Self::nr_5g) or [DVB-T2](Self::dvb_t2) preset
    /// using the code's [standard identity](LdpcCode::flooding_profile).
    ///
    /// For other codes, starts with the DVB-T2 preset and divides the
    /// available belief range (`127 - channel_limit`) by the maximum column
    /// degree of H, with a divisor of at least one. Rounds down and clamps
    /// the message limit to `1..=dvb_t2().message_limit()`. This reserves
    /// room for the channel LLR and each incoming message where the range
    /// permits. Finding the maximum degree takes O(n) time.
    ///
    /// Override the quantization and update parameters with [`Self::new`],
    /// and the input scale and cap guard with [`Self::with_llr_scale`],
    /// [`Self::with_guard_multiple`] and [`Self::with_fixed_scale`].
    #[must_use]
    pub fn for_code(code: &LdpcCode) -> Self {
        match code.flooding_profile() {
            Some(FloodingProfile::Nr5g(_)) => Self::nr_5g(),
            Some(FloodingProfile::DvbT2 { .. }) => Self::dvb_t2(),
            None => {
                let config = Self::dvb_t2();
                let h = code.tanner_matrix();
                let degree = (0..h.cols())
                    .map(|col| h.col_iter(col).len())
                    .max()
                    .unwrap_or(0);
                let headroom = LAYER_SATURATION as usize - usize::from(config.channel_limit());
                let limit =
                    (headroom / degree.max(1)).clamp(1, usize::from(config.message_limit()));
                Self {
                    params: LayerParams::new(config.rule(), limit as u8),
                    ..config
                }
            }
        }
    }

    /// The check rule.
    #[must_use]
    pub fn rule(&self) -> LayeredRule {
        self.params.rule()
    }

    /// Quanta per unit of natural-log channel LLR.
    #[must_use]
    pub fn channel_scale(&self) -> f32 {
        self.channel_scale
    }

    /// The input LLRs' scale relative to natural-log, 1 by default.
    #[must_use]
    pub fn llr_scale(&self) -> f32 {
        self.llr_scale
    }

    /// Whether the cap guard of [`Self::frame_scale`] applies.
    #[must_use]
    pub fn cap_guard(&self) -> bool {
        self.cap_guard
    }

    /// The cap guard's multiple of the mean channel magnitude.
    #[must_use]
    pub fn guard_multiple(&self) -> f32 {
        self.guard_multiple
    }

    /// The quantizer scale of a frame. The base scale is
    /// `b = channel_scale / llr_scale`; without the cap guard the result is
    /// `b`. With it, `m` is the mean magnitude of the frame's finite nonzero
    /// LLRs, and the result is `max(min(b, C / (g m)), min(b, C / FILLER_LLR))`
    /// for channel limit `C` and guard multiple `g`, or `b` when no LLR
    /// counts: the channel limit stays at least `g` times the mean magnitude,
    /// and fillers stay saturated.
    /// `m` is the `f32` sum of the magnitudes over 16 partial sums by index
    /// modulo 16, added in partial-sum order, divided by their count, so the
    /// scale is one function of the frame. Takes O(`llrs.len()`) time.
    #[must_use]
    pub fn frame_scale(&self, llrs: &[Llr]) -> f32 {
        let base = self.channel_scale / self.llr_scale;
        if !self.cap_guard {
            return base;
        }
        let mut sums = [0.0f32; 16];
        let mut counts = [0u32; 16];
        let (blocks, remainder) = llrs.as_chunks::<16>();
        // A lane gains at most one per block. Flush only the integer
        // counters between chunks to preserve the f32 addition order.
        let mut count = 0;
        for chunk in blocks.chunks(u32::MAX as usize) {
            count += magnitude_count(std::mem::take(&mut counts));
            for block in chunk {
                add_magnitudes(&mut sums, &mut counts, block);
            }
        }
        count += finish_magnitudes(&mut sums, counts, remainder);
        if count == 0 {
            return base;
        }
        let mean = sums.iter().fold(0.0, |total, &sum| total + sum) / count as f32;
        let limit = f32::from(self.channel_limit);
        base.min(limit / (self.guard_multiple * mean))
            .max(base.min(limit / FILLER_LLR))
    }

    /// The magnitude bound of a quantized channel LLR.
    #[must_use]
    pub fn channel_limit(&self) -> u8 {
        self.channel_limit
    }

    /// The magnitude bound of a check-to-variable message.
    #[must_use]
    pub fn message_limit(&self) -> u8 {
        self.params.message_limit()
    }

    /// Whether decoding stops after the first settled iteration, as
    /// [`LayeredDecoder::decode_codeword_into`] states.
    #[must_use]
    pub fn early_termination(&self) -> bool {
        self.early_termination
    }

    /// Quantizes one channel LLR at `scale`, normally the frame's
    /// [`Self::frame_scale`], rounding half away from zero; NaN maps to zero
    /// and infinities to the channel limit.
    #[must_use]
    pub fn quantize(&self, llr: Llr, scale: f32) -> i8 {
        // Adding 1.5 * 2^23 rounds a magnitude below 2^22 to an integer in
        // the low mantissa bits, ties to even; the exact remainder finds the
        // ties to round up. This vectorizes where `f32::round` (a libm call
        // on baseline x86-64) and saturating casts do not. Clamping before
        // rounding is exact because the limit is an integer.
        const MAGIC: f32 = 12_582_912.0;
        let scaled = llr.value() * scale;
        let magnitude = if scaled.is_nan() {
            0.0
        } else {
            scaled.abs().min(f32::from(self.channel_limit))
        };
        let shifted = magnitude + MAGIC;
        let tie = u32::from(magnitude - (shifted - MAGIC) == 0.5);
        let level = (shifted.to_bits() - MAGIC.to_bits() + tie) as i8;
        if scaled.is_sign_negative() {
            -level
        } else {
            level
        }
    }
}

/// Why a [`LayeredDecoder`] has no schedule for a code.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayerError {
    /// A padded message or schedule array exceeds the addressable slice size.
    ScheduleTooLarge,
    /// A layer names a check index at or beyond the code's `m`.
    CheckOutOfRange {
        /// The offending check.
        check: usize,
    },
    /// A check appears in more than one layer position.
    DuplicateCheck {
        /// The offending check.
        check: usize,
    },
    /// A check appears in no layer.
    MissingCheck {
        /// The first missing check.
        check: usize,
    },
    /// Two checks of one layer share a variable.
    SharedVariable {
        /// The layer's position in the partition.
        layer: usize,
        /// The shared variable.
        variable: usize,
    },
}

impl std::fmt::Display for LayerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ScheduleTooLarge => {
                write!(
                    f,
                    "padded messages or metadata exceed the addressable slice size"
                )
            }
            Self::CheckOutOfRange { check } => write!(f, "check {check} is out of range"),
            Self::DuplicateCheck { check } => write!(f, "check {check} appears twice"),
            Self::MissingCheck { check } => write!(f, "check {check} is in no layer"),
            Self::SharedVariable { layer, variable } => {
                write!(f, "layer {layer} shares variable {variable}")
            }
        }
    }
}

impl std::error::Error for LayerError {}

/// Each check's variables in ascending order.
fn code_rows(code: &LdpcCode) -> Vec<Vec<usize>> {
    let h = code.tanner_matrix();
    (0..code.m())
        .map(|check| {
            let mut columns: Vec<usize> = h.row_iter(check).collect();
            columns.sort_unstable();
            columns
        })
        .collect()
}

// The DVB row permutation changes the update order. Recover it only
// when the lifted checks agree in the original coordinates.
fn indexed_dvb(code: &LdpcCode) -> Option<QuasiCyclicLdpc> {
    use super::dvb_t2::{builder, dvb_t2_matrices::CODE_TABLES, DvbParams};

    CODE_TABLES.iter().find_map(|&(frame, rate, table)| {
        let params = DvbParams::for_code(frame, rate);
        if (params.m, params.n) != (code.m(), code.n()) {
            return None;
        }
        let qc = builder::build_dvb_quasi_cyclic(table, &params);
        code.matches_quasi_cyclic(&qc).then_some(qc)
    })
}

// A layer pads every lane to the largest degree. Limiting a mixed
// group to one kernel vector bounds the padding per edge.
fn consecutive_layers(rows: &[Vec<usize>], n: usize) -> Vec<Vec<usize>> {
    let mut layers = Vec::new();
    let mut start = 0;
    let mut owner = vec![usize::MAX; n];
    for (check, columns) in rows.iter().enumerate() {
        if check - start == LAYER_LANES || columns.iter().any(|&v| owner[v] == start) {
            layers.push((start..check).collect());
            start = check;
        }
        for &v in columns {
            owner[v] = start;
        }
    }
    if start < rows.len() {
        layers.push((start..rows.len()).collect());
    }
    layers
}

/// Splits each group of checks into layers: in group order, each check joins
/// the first of its group's layers it shares no variable with. Takes
/// O(m + n s + E s) time for m checks, n variables, E edges and at most
/// s layers per nonempty group.
fn split_conflicts(rows: &[Vec<usize>], n: usize, groups: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut layers: Vec<Vec<usize>> = Vec::new();
    // stamps[s][v] == group + 1 when variable v is in the group's layer s.
    let mut stamps: Vec<Vec<usize>> = Vec::new();
    for (group, checks) in groups.iter().enumerate() {
        let first = layers.len();
        for &check in checks {
            let open = layers.len() - first;
            let sub = stamps[..open]
                .iter()
                .position(|stamp| rows[check].iter().all(|&v| stamp[v] != group + 1))
                .unwrap_or(open);
            if sub == open {
                layers.push(Vec::new());
                if stamps.len() == sub {
                    stamps.push(vec![0; n]);
                }
            }
            for &v in &rows[check] {
                stamps[sub][v] = group + 1;
            }
            layers[first + sub].push(check);
        }
    }
    layers
}

/// A contiguous copy between the posterior and a layer buffer.
#[derive(Debug, Clone, Copy)]
struct Run {
    offset: usize,
    var: usize,
    len: usize,
}

/// Schedule positions `schedule..schedule + len` hold the code variables
/// `code + i * step`.
#[derive(Debug, Clone, Copy)]
struct Stride {
    schedule: usize,
    code: usize,
    step: usize,
    len: usize,
}

/// Splits a variable order into maximal arithmetic runs of positive step;
/// the column orders of DVB-T2 parity are transposes, a few hundred runs.
fn strides(order: &[usize]) -> Result<Vec<Stride>, LayerError> {
    let mut strides = Vec::new();
    let mut start = 0;
    while start < order.len() {
        let code = order[start];
        let mut len = 1;
        let mut step = 1;
        for pair in order[start..].windows(2) {
            let Some(delta) = pair[1].checked_sub(pair[0]) else {
                break;
            };
            if delta == 0 || (len > 1 && delta != step) {
                break;
            }
            step = delta;
            len += 1;
        }
        append_entry(
            &mut strides,
            Stride {
                schedule: start,
                code,
                step,
                len,
            },
        )?;
        start += len;
    }
    Ok(strides)
}

/// One layer: its checks of degree two or more, as lanes.
#[derive(Debug, Clone)]
struct Layer {
    degree: usize,
    /// Checks of the layer, the first `width` of its `stride` lanes.
    width: usize,
    stride: usize,
    messages: usize,
    runs: std::ops::Range<usize>,
    absent: std::ops::Range<usize>,
}

/// Layers over the code's checks, with edge maps into the posterior.
///
/// Lane `i`, slot `k` of a layer is the `k`-th variable, ascending, of the
/// layer's `i`-th check of degree two or more. A slot past a check's degree is
/// absent and enters each update as a saturated positive input with a zero
/// message, which leaves the check's real messages unchanged. Checks of degree
/// at most one send only zero messages and appear only in the syndrome.
#[derive(Clone)]
struct Schedule {
    n: usize,
    layers: Vec<Layer>,
    runs: Vec<Run>,
    absent: Vec<usize>,
    singletons: Vec<usize>,
    message_len: usize,
    buffer_len: usize,
    max_stride: usize,
}

fn array_end<T>(start: usize, additional: usize) -> Result<usize, LayerError> {
    let end = start
        .checked_add(additional)
        .ok_or(LayerError::ScheduleTooLarge)?;
    std::alloc::Layout::array::<T>(end).map_err(|_| LayerError::ScheduleTooLarge)?;
    Ok(end)
}

// Once doubling would exceed the slice limit, take half the remaining
// space at a time rather than reallocating for each additional element.
fn bounded_growth<T>(capacity: usize, required: usize) -> usize {
    let limit = isize::MAX as usize / size_of::<T>();
    required.max(capacity + (limit - capacity).div_ceil(2))
}

fn reserve_entries<T>(entries: &mut Vec<T>, end: usize) {
    let capacity = entries.capacity();
    if end <= capacity {
        return;
    }
    if capacity > isize::MAX as usize / size_of::<T>() / 2 {
        let target = bounded_growth::<T>(capacity, end);
        entries.reserve_exact(target - entries.len());
    } else {
        entries.reserve(end - entries.len());
    }
}

fn append_entry<T>(entries: &mut Vec<T>, entry: T) -> Result<(), LayerError> {
    let end = array_end::<T>(entries.len(), 1)?;
    reserve_entries(entries, end);
    entries.push(entry);
    Ok(())
}

// This bound also proves that every slot × stride + lane offset fits.
fn message_end(start: usize, degree: usize, stride: usize) -> Result<usize, LayerError> {
    let slots = degree
        .checked_mul(stride)
        .ok_or(LayerError::ScheduleTooLarge)?;
    array_end::<i8>(start, slots)
}

fn absent_range(
    start: usize,
    degree: usize,
    lanes: &[Vec<usize>],
) -> Result<std::ops::Range<usize>, LayerError> {
    let absent = lanes.iter().map(|lane| degree - lane.len()).sum();
    Ok(start..array_end::<usize>(start, absent)?)
}

impl Schedule {
    fn new(n: usize, rows: &[Vec<usize>], partition: &[Vec<usize>]) -> Result<Self, LayerError> {
        let mut seen = vec![false; rows.len()];
        let mut owner = vec![usize::MAX; n];
        let mut schedule = Self {
            n,
            layers: Vec::new(),
            runs: Vec::new(),
            absent: Vec::new(),
            singletons: Vec::new(),
            message_len: 0,
            buffer_len: 0,
            max_stride: 0,
        };
        for (index, layer) in partition.iter().enumerate() {
            let mut lanes: Vec<Vec<usize>> = Vec::new();
            for &check in layer {
                if check >= rows.len() {
                    return Err(LayerError::CheckOutOfRange { check });
                }
                if std::mem::replace(&mut seen[check], true) {
                    return Err(LayerError::DuplicateCheck { check });
                }
                let columns = &rows[check];
                for &variable in columns {
                    if std::mem::replace(&mut owner[variable], index) == index {
                        return Err(LayerError::SharedVariable {
                            layer: index,
                            variable,
                        });
                    }
                }
                match columns.len() {
                    0 => {}
                    1 => append_entry(&mut schedule.singletons, columns[0])?,
                    _ => lanes.push(columns.clone()),
                }
            }
            if !lanes.is_empty() {
                schedule.push_layer(&lanes)?;
            }
        }
        if let Some(check) = seen.iter().position(|&s| !s) {
            return Err(LayerError::MissingCheck { check });
        }
        Ok(schedule)
    }

    fn push_layer(&mut self, lanes: &[Vec<usize>]) -> Result<(), LayerError> {
        let degree = lanes.iter().map(Vec::len).max().unwrap_or(0);
        let stride = lanes
            .len()
            .checked_next_multiple_of(LAYER_LANES)
            .ok_or(LayerError::ScheduleTooLarge)?;
        let end = message_end(self.message_len, degree, stride)?;
        let absent = absent_range(self.absent.len(), degree, lanes)?;
        reserve_entries(&mut self.absent, absent.end);
        let runs_start = self.runs.len();
        for slot in 0..degree {
            let mut open: Option<Run> = None;
            for (lane, columns) in lanes.iter().enumerate() {
                let offset = slot * stride + lane;
                let Some(&var) = columns.get(slot) else {
                    self.absent.push(offset);
                    if let Some(run) = open.take() {
                        append_entry(&mut self.runs, run)?;
                    }
                    continue;
                };
                match &mut open {
                    Some(run)
                        if offset.checked_sub(run.offset) == Some(run.len)
                            && var.checked_sub(run.var) == Some(run.len) =>
                    {
                        run.len += 1;
                    }
                    _ => {
                        if let Some(run) = open.replace(Run {
                            offset,
                            var,
                            len: 1,
                        }) {
                            append_entry(&mut self.runs, run)?;
                        }
                    }
                }
            }
            if let Some(run) = open {
                append_entry(&mut self.runs, run)?;
            }
        }
        append_entry(
            &mut self.layers,
            Layer {
                degree,
                width: lanes.len(),
                stride,
                messages: self.message_len,
                runs: runs_start..self.runs.len(),
                absent,
            },
        )?;
        self.message_len = end;
        self.buffer_len = self.buffer_len.max(degree * stride);
        self.max_stride = self.max_stride.max(stride);
        Ok(())
    }
}

/// Layered min-sum decoder over saturating `i8` messages, vectorized across
/// the checks of each layer.
///
/// Its quality measure is frame error rate; its decisions are not those of
/// the flooding [`super::LdpcDecoder`] frame for frame.
#[derive(Clone)]
pub struct LayeredDecoder {
    schedule: Schedule,
    config: LayeredConfig,
    kernel: LayerKernel,
    pack_signs: PackSignsFn,
    backend: LaneBackend,
    /// Beliefs in schedule variable order.
    posterior: Vec<i8>,
    /// The code variables of the schedule variables, when the orders differ.
    strides: Option<Vec<Stride>>,
    /// Beliefs in code variable order, when the orders differ.
    output: Vec<i8>,
    messages: Vec<i8>,
    /// Packed decisions of the last decode.
    words: Vec<u64>,
    buffer: Vec<i8>,
    hard: Vec<u8>,
    parity: Vec<u8>,
    last_iterations: usize,
}

impl std::fmt::Debug for LayeredDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayeredDecoder")
            .field("n", &self.schedule.n)
            .field("layers", &self.schedule.layers.len())
            .field("config", &self.config)
            .field("backend", &self.backend)
            .field("last_iterations", &self.last_iterations)
            .finish_non_exhaustive()
    }
}

impl LayeredDecoder {
    /// Creates a decoder with the configuration [`LayeredConfig::for_code`]
    /// derives, layered as in [`Self::with_config`].
    ///
    /// # Errors
    ///
    /// As [`Self::with_config`].
    pub fn new(code: &LdpcCode) -> Result<Self, LayerError> {
        Self::with_config(code, LayeredConfig::for_code(code))
    }

    /// Layers retained QC structure by ascending base row block. Without
    /// retained structure, an exact indexed DVB-T2 matrix uses its standard
    /// QC order. All other matrices use ascending check order, grouping
    /// consecutive checks until a variable repeats or a vector fills.
    /// The configuration is used unchanged in every case.
    ///
    /// QC schedules use lifted coordinates to keep circulants contiguous.
    /// Each check joins the first layer of its block with no shared variable,
    /// in lifted-row order. Uses AVX2 when supported by the build and host.
    ///
    /// For m checks, n variables, E edges and maximum degree d, consecutive
    /// scheduling takes O(m + n + E log(d + 1)) time and O(m + n + E) space.
    /// A DVB-T2 probe of matching dimensions additionally expands and compares
    /// the candidate with E' edges, taking O(m + n + E log(d + 1) + E' log(E' + 1))
    /// time and O(m + n + E + E') space.
    ///
    /// For C circulants of lift z and at most s layers per row block, QC
    /// scheduling takes O(m + n(s + 1) + C z + E (log(d + 1) + s) + P) time
    /// and O(m + n(s + 1) + C z + P + E) space. Expansion visits masked rows
    /// too. P is the sum of maximum degree times padded lane count over layers.
    /// Consecutive scheduling bounds each layer to one vector, so P is O(E)
    /// there. In a wide layer with unequal degrees P can greatly exceed E.
    ///
    /// # Errors
    ///
    /// Returns a [`LayerError`] if the derived partition fails validation or
    /// its padded messages or metadata exceed the addressable slice size.
    pub fn with_config(code: &LdpcCode, config: LayeredConfig) -> Result<Self, LayerError> {
        let recovered;
        let qc = if let Some(qc) = code.quasi_cyclic() {
            qc
        } else if let Some(qc) = indexed_dvb(code) {
            recovered = qc;
            &recovered
        } else {
            let rows = code_rows(code);
            let partition = consecutive_layers(&rows, code.n());
            let schedule = Schedule::new(code.n(), &rows, &partition)?;
            return Self::from_schedule(schedule, None, config);
        };
        let (z, m, n) = (
            qc.expansion_factor(),
            qc.expanded_rows(),
            qc.expanded_cols(),
        );
        let lifted = qc.clone().with_orders((0..m).collect(), (0..n).collect());
        let mut rows = vec![Vec::new(); m];
        for (row, column) in lifted.to_edges() {
            rows[row].push(column);
        }
        for row in &mut rows {
            row.sort_unstable();
        }
        let blocks: Vec<Vec<usize>> = (0..qc.base_rows())
            .map(|block| (block * z..(block + 1) * z).collect())
            .collect();
        let partition = split_conflicts(&rows, n, &blocks);
        let schedule = Schedule::new(n, &rows, &partition)?;
        let variables = qc.col_order();
        Self::from_schedule(schedule, variables, config)
    }

    /// Layers a code by an explicit partition of its checks, updated in the
    /// given order. Within a layer, lanes follow the listed check order.
    /// For a valid partition with k layers, construction takes
    /// O(k + m + n + E log(d + 1) + P) time and O(m + n + E + P) space
    /// with the notation of [`Self::with_config`].
    ///
    /// # Errors
    ///
    /// Returns a [`LayerError`] unless every check appears exactly once,
    /// no two checks of one layer share a variable, and each schedule array
    /// fits in an addressable slice.
    pub fn with_layers(
        code: &LdpcCode,
        partition: &[Vec<usize>],
        config: LayeredConfig,
    ) -> Result<Self, LayerError> {
        let schedule = Schedule::new(code.n(), &code_rows(code), partition)?;
        Self::from_schedule(schedule, None, config)
    }

    fn from_schedule(
        schedule: Schedule,
        variables: Option<&[usize]>,
        config: LayeredConfig,
    ) -> Result<Self, LayerError> {
        let strides = variables.map(strides).transpose()?;
        let (kernel, pack_signs, backend) = (
            LayerKernel::portable(),
            pack_signs_portable as PackSignsFn,
            LaneBackend::Portable,
        );
        #[cfg(feature = "simd")]
        let (kernel, pack_signs, backend) = gf2_kernels_simd::ldpc_layered::detect()
            .zip(gf2_kernels_simd::ldpc_signs::detect())
            .map_or((kernel, pack_signs, backend), |(fns, pack)| {
                (fns, pack, LaneBackend::Avx2)
            });
        Ok(Self {
            posterior: vec![0; schedule.n],
            output: if variables.is_some() {
                vec![0; schedule.n]
            } else {
                Vec::new()
            },
            strides,
            messages: vec![0; schedule.message_len],
            words: Vec::with_capacity(schedule.n.div_ceil(64)),
            buffer: vec![0; schedule.buffer_len],
            hard: vec![0; schedule.n],
            parity: vec![0; schedule.max_stride],
            schedule,
            config,
            kernel,
            pack_signs,
            backend,
            last_iterations: 0,
        })
    }

    /// Selects the portable kernel on every host.
    #[must_use]
    pub fn with_portable_kernel(mut self) -> Self {
        self.kernel = LayerKernel::portable();
        self.pack_signs = pack_signs_portable;
        self.backend = LaneBackend::Portable;
        self
    }

    /// The backend of the selected kernel.
    #[must_use]
    pub fn backend(&self) -> LaneBackend {
        self.backend
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &LayeredConfig {
        &self.config
    }

    /// Iterations the last decode performed.
    #[must_use]
    pub fn last_iterations(&self) -> usize {
        self.last_iterations
    }

    /// Terminal quantized beliefs, or zeros before the first decode; a zero
    /// cap leaves the quantized channel values. A negative value decides 1.
    #[must_use]
    pub fn posterior(&self) -> &[i8] {
        if self.strides.is_some() {
            &self.output
        } else {
            &self.posterior
        }
    }

    /// Decodes a mother-code frame, overwriting `codeword` with all n hard bits.
    ///
    /// One iteration updates every layer in order; each layer reads the
    /// beliefs its predecessors wrote. Early termination stops after the
    /// first iteration in which no decision changed and every check was
    /// satisfied at its update. Each iteration takes O(E + P) time for E edges
    /// and P padded message slots as in [`Self::with_config`]. The decoder
    /// reuses its workspace. Only `codeword` may grow.
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len()` differs from the code's `n`.
    pub fn decode_codeword_into(
        &mut self,
        llrs: &[Llr],
        max_iterations: usize,
        codeword: &mut BitVec,
    ) -> DecodeIntoResult {
        assert_eq!(llrs.len(), self.schedule.n, "LLR length must equal n");
        // Quantize in code order, which vectorizes, then permute bytes.
        let quantized = match &self.strides {
            Some(_) => &mut self.output,
            None => &mut self.posterior,
        };
        let scale = self.config.frame_scale(llrs);
        for (slot, &llr) in quantized.iter_mut().zip(llrs) {
            *slot = self.config.quantize(llr, scale);
        }
        if let Some(strides) = &self.strides {
            for run in strides {
                let (schedule, len) = (run.schedule, run.len);
                let (code, step) = (run.code, run.step);
                let to = &mut self.posterior[schedule..schedule + len];
                let from = &self.output[code..=code + (len - 1) * step];
                for (slot, &value) in to.iter_mut().zip(from.iter().step_by(step)) {
                    *slot = value;
                }
            }
        }
        self.messages.fill(0);

        let mut iterations = 0;
        let mut settled = false;
        for iteration in 0..max_iterations {
            iterations = iteration + 1;
            settled = true;
            for index in 0..self.schedule.layers.len() {
                settled &= self.update_layer(index);
            }
            // A settled sweep changed no decision and found every check of
            // degree two or more satisfied, so the syndrome passes exactly
            // when the single-variable checks do.
            settled &= self
                .schedule
                .singletons
                .iter()
                .all(|&v| self.posterior[v] >= 0);
            if self.config.early_termination && settled {
                break;
            }
        }
        self.last_iterations = iterations;
        let syndrome_check_passed = settled || self.syndrome_passes();
        codeword.clear();
        let beliefs = match &self.strides {
            Some(strides) => {
                for run in strides {
                    let (schedule, len) = (run.schedule, run.len);
                    let (code, step) = (run.code, run.step);
                    let from = &self.posterior[schedule..schedule + len];
                    let to = &mut self.output[code..=code + (len - 1) * step];
                    for (slot, &value) in to.iter_mut().step_by(step).zip(from) {
                        *slot = value;
                    }
                }
                &self.output
            }
            None => &self.posterior,
        };
        self.words.resize(beliefs.len().div_ceil(64), 0);
        (self.pack_signs)(beliefs, &mut self.words);
        codeword.resize(beliefs.len(), false);
        codeword.write_bits(0, &self.words, beliefs.len());
        DecodeIntoResult {
            iterations,
            converged: syndrome_check_passed,
            syndrome_check_passed,
            queries: None,
        }
    }

    /// Updates one layer and returns whether it is settled.
    fn update_layer(&mut self, index: usize) -> bool {
        let layer = &self.schedule.layers[index];
        let length = layer.degree * layer.stride;
        let buffer = &mut self.buffer[..length];
        let messages = &mut self.messages[layer.messages..layer.messages + length];
        let runs = &self.schedule.runs[layer.runs.clone()];
        for run in runs {
            let (offset, var, len) = (run.offset, run.var, run.len);
            buffer[offset..offset + len].copy_from_slice(&self.posterior[var..var + len]);
        }
        for &offset in &self.schedule.absent[layer.absent.clone()] {
            buffer[offset] = LAYER_SATURATION;
            messages[offset] = 0;
        }
        let settled = self.kernel.update_layer(
            self.config.params,
            buffer,
            messages,
            layer.degree,
            layer.stride,
            layer.width,
        );
        for run in runs {
            let (offset, var, len) = (run.offset, run.var, run.len);
            self.posterior[var..var + len].copy_from_slice(&buffer[offset..offset + len]);
        }
        settled
    }

    fn syndrome_passes(&mut self) -> bool {
        for (bit, &value) in self.hard.iter_mut().zip(&self.posterior) {
            *bit = u8::from(value < 0);
        }
        if self.schedule.singletons.iter().any(|&v| self.hard[v] != 0) {
            return false;
        }
        for layer in &self.schedule.layers {
            let parity = &mut self.parity[..layer.stride];
            parity.fill(0);
            for run in &self.schedule.runs[layer.runs.clone()] {
                let lane = run.offset % layer.stride;
                let (var, len) = (run.var, run.len);
                for (p, &h) in parity[lane..lane + len]
                    .iter_mut()
                    .zip(&self.hard[var..var + len])
                {
                    *p ^= h;
                }
            }
            if parity.iter().any(|&p| p != 0) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn run_preserves_variables_above_u32() {
        let high = u32::MAX as usize + 1;
        let mut schedule = Schedule::new(0, &[], &[]).unwrap();
        schedule.push_layer(&[vec![1, high]]).unwrap();
        assert_eq!(schedule.runs[1].var, high);
        let mut schedule = Schedule::new(0, &[], &[]).unwrap();
        schedule
            .push_layer(&[vec![1, high - 1], vec![2, high]])
            .unwrap();
        assert_eq!(schedule.runs[1].var, high - 1);
        assert_eq!(schedule.runs[1].len, 2);
    }

    #[test]
    fn absent_metadata_needs_more_than_one_byte_per_slot() {
        let lanes = [vec![0, 1], vec![2, 3, 4]];
        let max = isize::MAX as usize / size_of::<usize>();
        assert_eq!(absent_range(max - 1, 3, &lanes), Ok(max - 1..max));
        assert_eq!(
            absent_range(max, 3, &lanes),
            Err(LayerError::ScheduleTooLarge)
        );
        #[cfg(target_pointer_width = "32")]
        {
            let mut wide: Vec<_> = (0..32768)
                .map(|i| vec![16387 + 2 * i, 16388 + 2 * i])
                .collect();
            wide[0] = (0..16387).collect();
            assert!(message_end(0, 16387, wide.len()).is_ok());
            assert_eq!(
                absent_range(0, 16387, &wide),
                Err(LayerError::ScheduleTooLarge)
            );
        }
    }

    #[test]
    fn growth_near_the_slice_limit_still_fits() {
        fn check<T>() {
            let max = isize::MAX as usize / size_of::<T>();
            let capacity = max / 2 + 1;
            let required = array_end::<T>(capacity, 1).unwrap();
            let doubled = capacity * 2;
            assert!(std::alloc::Layout::array::<T>(doubled).is_err());
            let target = bounded_growth::<T>(capacity, required);
            assert_eq!(bounded_growth::<T>(capacity, max), max);
            assert!((required..=max).contains(&target));
            assert!(target > required);
        }
        check::<usize>();
        check::<Layer>();
        check::<Stride>();
        check::<Run>();
    }

    #[test]
    fn metadata_limits_use_the_stored_element_size() {
        fn check<T>() {
            let max = isize::MAX as usize / size_of::<T>();
            assert_eq!(array_end::<T>(max - 1, 1), Ok(max));
            assert_eq!(array_end::<T>(max, 1), Err(LayerError::ScheduleTooLarge));
        }
        check::<Run>();
        check::<Layer>();
        check::<Stride>();
    }

    #[test]
    fn padded_message_limits_are_checked_before_allocation() {
        let max = isize::MAX as usize;
        assert_eq!(message_end(max - LAYER_LANES, 1, LAYER_LANES), Ok(max));
        for (start, degree) in [(max, 1), (usize::MAX - LAYER_LANES + 1, 1), (0, usize::MAX)] {
            assert_eq!(
                message_end(start, degree, LAYER_LANES),
                Err(LayerError::ScheduleTooLarge)
            );
        }
        #[cfg(target_pointer_width = "64")]
        {
            let high = u32::MAX as usize + 1;
            assert_eq!(
                message_end(0, high / LAYER_LANES + 1, LAYER_LANES),
                Ok(high + LAYER_LANES)
            );
        }
    }

    #[test]
    fn strides_use_unsigned_differences_even_across_the_signed_limit() {
        let high = isize::MAX as usize + 1;
        let runs = strides(&[1, high + 1, 0, high, high + 2, high + 4]).unwrap();
        let pieces: Vec<_> = runs
            .iter()
            .map(|r| (r.schedule, r.code, r.step, r.len))
            .collect();
        assert_eq!(
            pieces,
            [(0, 1, high, 2), (2, 0, high, 2), (4, high + 2, 2, 2)]
        );
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
#[test]
fn frame_scale_counts_the_tail_after_full_lanes() {
    let full = 16 * u32::MAX as usize;
    for len in 0..16 {
        let mut sums = [0.0; 16];
        let tail = [Llr::new(-1.0); 15];
        let count = finish_magnitudes(&mut sums, [u32::MAX; 16], &tail[..len]);
        assert_eq!(count, full + len);
        assert_eq!(
            sums,
            std::array::from_fn(|i| if i < len { 1.0 } else { 0.0 })
        );
    }
}

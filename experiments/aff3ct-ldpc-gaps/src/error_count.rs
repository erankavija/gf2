//! Resumable information-frame counts over keyed LDPC streams.

use experiments_common::ldpc::{self, Code, CodeFrames, Stream, WaveMask};
use experiments_common::{publish_atomic, ExecutionLog, RepositoryRoot, RunRecord, Sha256Digest};
use gf2_stats::intervals::{clopper_pearson_interval, empirical_bernstein_interval};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

mod supervisor;
pub use supervisor::Batch;

pub mod cli;

#[cfg(test)]
mod tests;

const LOG: &str = "execution.jsonl";
const MANIFEST: &str = "manifest.json";
// Bound staged wave masks to 256 KiB even at width one.
const MAX_BATCH_FRAMES: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    Aff3ct,
    Gf2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Stage {
    Calibration = 16,
    Qualification = 17,
    Development = 18,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub side: Side,
    pub code: Code,
    pub words: [String; 3],
    pub workers: usize,
    pub call_batch: usize,
    pub wave: usize,
    pub seed: u64,
    pub frame_ceiling: u64,
    pub core_hour_ceiling: f64,
    pub batch_core_hours: f64,
}

impl Settings {
    fn validate(&self) -> io::Result<()> {
        if self.workers == 0
            || !matches!(self.call_batch, 1 | 8 | 16 | 32)
            || !matches!(self.wave, 1 | 8 | 16 | 32)
            || !self.call_batch.is_multiple_of(self.wave)
            || (self.side == Side::Aff3ct && self.call_batch != self.wave)
        {
            return Err(invalid("invalid worker count, call batch or native wave"));
        }
        if matches!(self.seed, 138160001..=138160003) {
            return Err(invalid("the seed belongs to the pilot or probe"));
        }
        if self.frame_ceiling == 0
            || !positive(self.core_hour_ceiling * 3600.0)
            || !positive(self.reserve())
        {
            return Err(invalid("ceilings and reserve must be finite and positive"));
        }
        supervisor::work_window(self)?;
        Ok(())
    }

    fn digest(&self) -> io::Result<Sha256Digest> {
        Ok(Sha256Digest::of(&serde_json::to_vec(self)?))
    }

    fn reserve(&self) -> f64 {
        self.batch_core_hours * 3600.0
    }

    fn waves_per_call(&self) -> usize {
        self.call_batch / self.wave
    }
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn nonnegative(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub settings: Settings,
    pub record: RunRecord,
}

impl Manifest {
    pub fn observe(settings: Settings, root: &RepositoryRoot) -> io::Result<Self> {
        settings.validate()?;
        let record = RunRecord::observe(
            root,
            settings.digest()?,
            settings.seed,
            ldpc::rng_identity(),
        )?;
        Ok(Self { settings, record })
    }

    fn validate(&self) -> io::Result<()> {
        self.settings.validate()?;
        if self.record.identity.configuration_sha256 != self.settings.digest()?
            || self.record.identity.seed != self.settings.seed
            || self.record.identity.rng != ldpc::rng_identity()
        {
            return Err(invalid("run identity differs from count settings"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointSpec {
    pub stage: Stage,
    pub point: u16,
    pub ebn0_db: f64,
    pub frames: u64,
}

impl PointSpec {
    fn validate(self, settings: &Settings) -> io::Result<()> {
        if !self.ebn0_db.is_finite()
            || self.frames == 0
            || self.frames > 1 << 32
            || !self.frames.is_multiple_of(settings.call_batch as u64)
        {
            return Err(invalid(
                "a point needs finite Eb/N0 and a positive whole number of calls within the stream",
            ));
        }
        Ok(())
    }

    fn key(self) -> (Stage, u16) {
        (self.stage, self.point)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stop {
    FrameCeiling,
    CoreHourCeiling,
    Setup,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Event {
    Identity(Sha256Digest),
    Point(PointSpec),
    Begin {
        point: PointSpec,
        first: u64,
        calls: u64,
    },
    Result(DecodedBatch),
    End {
        core_seconds: f64,
    },
    Overrun {
        core_seconds: f64,
    },
    Stop {
        point: PointSpec,
        reason: Stop,
        overhead_seconds: f64,
    },
}

#[derive(Debug)]
struct Point {
    spec: PointSpec,
    masks: Vec<WaveMask>,
    core_seconds: f64,
}

impl Point {
    fn frames(&self, wave: usize) -> u64 {
        self.masks.len() as u64 * wave as u64
    }

    fn summary(&self, wave: usize, level: f64) -> Summary {
        let frames = self.frames(wave);
        let waves = self.masks.len() as u64;
        let frame_errors = ldpc::mask_total(&self.masks);
        let complete = frames == self.spec.frames;
        let error_rate = (frames > 0).then(|| frame_errors as f64 / frames as f64);
        let wave_variance = ldpc::wave_variance(&self.masks, wave);
        let dispersion = match (complete, error_rate, wave_variance) {
            (true, Some(p), Some(v)) if p > 0.0 && p < 1.0 => {
                Some(wave as f64 * v / (p * (1.0 - p)))
            }
            _ => None,
        };
        let interval = complete.then(|| {
            if wave == 1 {
                clopper_pearson_interval(frame_errors, frames, level)
            } else if let Some(v) = wave_variance {
                empirical_bernstein_interval(error_rate.expect("complete sample"), v, waves, level)
            } else {
                (0.0, 1.0)
            }
        });
        Summary {
            stage: self.spec.stage,
            point: self.spec.point,
            ebn0_db: self.spec.ebn0_db,
            complete,
            frames,
            waves,
            frame_errors,
            error_rate,
            wave,
            wave_variance,
            dispersion,
            interval,
            core_hours: self.core_seconds / 3600.0,
        }
    }
}

#[derive(Serialize)]
pub struct Summary {
    pub stage: Stage,
    pub point: u16,
    pub ebn0_db: f64,
    pub complete: bool,
    pub frames: u64,
    pub waves: u64,
    pub frame_errors: u64,
    pub error_rate: Option<f64>,
    pub wave: usize,
    pub wave_variance: Option<f64>,
    pub dispersion: Option<f64>,
    pub interval: Option<(f64, f64)>,
    pub core_hours: f64,
}

#[derive(Default)]
struct Count {
    wave: usize,
    points: Vec<Point>,
    pending: Option<(usize, u64)>,
    staged: Option<Vec<WaveMask>>,
    observed: Option<serde_json::Value>,
    charged_frames: u64,
    charged_seconds: f64,
    stop: Option<Stop>,
}

impl Count {
    fn index(&self, spec: PointSpec) -> io::Result<Option<usize>> {
        let index = self
            .points
            .iter()
            .position(|point| point.spec.key() == spec.key());
        if index.is_some_and(|i| self.points[i].spec != spec) {
            return Err(invalid(
                "point already has a different Eb/N0 or frame count",
            ));
        }
        Ok(index)
    }

    fn declared(&self, spec: PointSpec) -> io::Result<usize> {
        self.index(spec)?
            .ok_or_else(|| invalid("event for an undeclared point"))
    }

    fn next_calls(&self, settings: &Settings, left: u64) -> u64 {
        left.min(MAX_BATCH_FRAMES)
            .min(settings.frame_ceiling - self.charged_frames)
            / settings.call_batch as u64
    }

    fn ceiling(&self, settings: &Settings, calls: u64) -> Option<Stop> {
        if calls == 0 {
            Some(Stop::FrameCeiling)
        } else if self.charged_seconds + settings.reserve() > settings.core_hour_ceiling * 3600.0 {
            Some(Stop::CoreHourCeiling)
        } else {
            None
        }
    }

    fn apply(&mut self, event: Event, settings: &Settings) -> io::Result<()> {
        if self.stop.is_some() && !matches!(event, Event::Overrun { .. }) {
            return Err(invalid("event after ceiling stop"));
        }
        match event {
            Event::Identity(_) => return Err(invalid("duplicate execution-log identity")),
            Event::Point(spec) => {
                spec.validate(settings)?;
                if self.index(spec)?.is_some() {
                    return Err(invalid("point already declared"));
                }
                self.points.push(Point {
                    spec,
                    masks: Vec::new(),
                    core_seconds: 0.0,
                });
            }
            Event::Begin {
                point,
                first,
                calls,
            } => {
                let index = self.declared(point)?;
                if first != self.points[index].frames(settings.wave)
                    || calls != self.next_calls(settings, point.frames - first)
                {
                    return Err(invalid("invalid batch boundary"));
                }
                if self.ceiling(settings, calls).is_some() {
                    return Err(invalid("batch exceeds a ceiling"));
                }
                let charged = settings.reserve();
                self.charged_frames += calls * settings.call_batch as u64;
                self.charged_seconds += charged;
                self.points[index].core_seconds += charged;
                // An earlier unmatched begin retains its full charge.
                self.pending = Some((index, calls));
                self.staged = None;
            }
            Event::Result(DecodedBatch {
                masks, observed, ..
            }) => {
                let (_, calls) = self
                    .pending
                    .ok_or_else(|| invalid("result without begin"))?;
                if self.staged.is_some()
                    || masks.is_empty()
                    || !masks.len().is_multiple_of(settings.waves_per_call())
                    || masks.len() as u64 > calls * settings.waves_per_call() as u64
                    || masks
                        .iter()
                        .any(|&mask| !ldpc::mask_fits(mask, settings.wave))
                    || self
                        .observed
                        .as_ref()
                        .is_some_and(|pinned| pinned != &observed)
                {
                    return Err(invalid("invalid batch result or changed decoder settings"));
                }
                self.observed = Some(observed);
                self.staged = Some(masks);
            }
            Event::Overrun { core_seconds } => {
                return Err(invalid(format!(
                    "counter exceeded its budget or receipt allowance at {core_seconds} core-seconds; count invalid"
                )));
            }
            Event::End { core_seconds } => {
                let (index, calls) = self.pending.ok_or_else(|| invalid("end without begin"))?;
                if !nonnegative(core_seconds) || core_seconds > settings.reserve() {
                    return Err(invalid("batch charge outside reserve"));
                }
                let masks = self
                    .staged
                    .take()
                    .ok_or_else(|| invalid("end without result"))?;
                self.pending = None;
                self.charged_frames -=
                    calls * settings.call_batch as u64 - masks.len() as u64 * settings.wave as u64;
                let entry = &mut self.points[index];
                entry.masks.extend(masks);
                entry.core_seconds =
                    (entry.core_seconds - settings.reserve()).max(0.0) + core_seconds;
                self.charged_seconds =
                    (self.charged_seconds - settings.reserve()).max(0.0) + core_seconds;
            }
            Event::Stop {
                point,
                reason,
                overhead_seconds,
            } => {
                let index = self.declared(point)?;
                let left = point.frames - self.points[index].frames(settings.wave);
                let calls = self.next_calls(settings, left);
                if left == 0
                    || !nonnegative(overhead_seconds)
                    || overhead_seconds > settings.reserve()
                    || self.charged_seconds + overhead_seconds > settings.core_hour_ceiling * 3600.0
                    || self.ceiling(settings, calls).unwrap_or(Stop::Setup) != reason
                {
                    return Err(invalid("invalid ceiling stop"));
                }
                self.charged_seconds += overhead_seconds;
                self.points[index].core_seconds += overhead_seconds;
                self.stop = Some(reason);
            }
        }
        Ok(())
    }

    fn read(path: &Path, manifest: &Manifest, digest: &Sha256Digest) -> io::Result<(Self, bool)> {
        let events = ExecutionLog::read::<Event>(path)?;
        let mut events = events.into_iter();
        let mut count = Self {
            wave: manifest.settings.wave,
            ..Self::default()
        };
        match events.next() {
            None => return Ok((count, false)),
            Some(Event::Identity(identity)) if &identity == digest => {}
            _ => return Err(invalid("execution log belongs to another manifest")),
        }
        for event in events {
            count.apply(event, &manifest.settings)?;
        }
        Ok((count, true))
    }
}

/// The result of one complete decoder call.
pub struct CallResult {
    pub masks: Vec<WaveMask>,
    pub routes: Vec<String>,
}

/// One worker's decoder and draw/score path.
pub trait Calls: Send {
    fn call(&mut self, point: PointSpec, first: u64) -> io::Result<CallResult>;
}

/// Child output held provisionally until the supervisor commits the charge.
#[derive(Debug, Serialize, Deserialize)]
pub struct DecodedBatch {
    observed: serde_json::Value,
    masks: Vec<WaveMask>,
    routes: Vec<Vec<String>>,
}

/// A decoder that returns its information decisions as frame-major bytes.
pub trait Decoder: Send {
    fn decode(&mut self, llrs: &[f32]) -> io::Result<(&[u8], Vec<String>)>;
}

/// Draws and scores one call at a time, retaining only its input frames.
pub struct FrameCalls<'a, D> {
    pub source: &'a CodeFrames,
    pub settings: &'a Settings,
    pub decoder: D,
}

impl<D: Decoder> Calls for FrameCalls<'_, D> {
    fn call(&mut self, point: PointSpec, first: u64) -> io::Result<CallResult> {
        let settings = self.settings;
        let stream = Stream {
            seed: settings.seed,
            stage: point.stage as u8,
            code: settings.code,
            point: point.point,
        };
        let k = self.source.code().k();
        let mut words = Vec::with_capacity(settings.call_batch);
        let mut llrs = Vec::with_capacity(settings.call_batch * self.source.code().n());
        for index in first..first + settings.call_batch as u64 {
            let frame = self.source.draw(&stream, index, point.ebn0_db);
            words.push(frame.word);
            llrs.extend(frame.llrs);
        }
        let (decisions, routes) = self.decoder.decode(&llrs)?;
        if decisions.len() != words.len() * k {
            return Err(invalid("decoder returned an unexpected information window"));
        }
        let masks = words
            .chunks_exact(settings.wave)
            .zip(decisions.chunks_exact(settings.wave * k))
            .map(|(words, decisions)| {
                words
                    .iter()
                    .zip(decisions.chunks_exact(k))
                    .enumerate()
                    .fold(0, |mask, (lane, (word, bits))| {
                        let wrong = ldpc::differs(word, 0..k, |i| bits[i] != 0);
                        mask | ldpc::lane_error(lane, wrong)
                    })
            })
            .collect();
        Ok(CallResult { masks, routes })
    }
}

/// Replay under the orphan fence before admitting any more work.
fn run(
    directory: &Path,
    manifest: &Manifest,
    point: PointSpec,
    mut started: Duration,
    clock: impl Fn() -> Duration,
    mut execute: impl FnMut(Batch, &fs::File) -> io::Result<DecodedBatch>,
) -> io::Result<Count> {
    manifest.validate()?;
    let settings = &manifest.settings;
    point.validate(settings)?;
    let path = directory.join(LOG);
    let mut log = ExecutionLog::open(&path)?;
    let lock = supervisor::fence(directory)?;
    let frozen = directory.join(MANIFEST);
    let bytes = match fs::read(&frozen) {
        Ok(bytes) => {
            let existing: Manifest = serde_json::from_slice(&bytes)?;
            existing.validate()?;
            if existing.record.identity != manifest.record.identity {
                return Err(invalid("count manifest differs from the requested executable, configuration, seed or host"));
            }
            bytes
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::metadata(&path)?.len() != 0 {
                return Err(invalid("execution log has no manifest"));
            }
            let bytes = serde_json::to_vec_pretty(manifest)?;
            publish_atomic(&frozen, &bytes)?;
            bytes
        }
        Err(error) => return Err(error),
    };
    let digest = Sha256Digest::of(&bytes);
    let (mut count, bound) = Count::read(&path, manifest, &digest)?;
    let index = count.index(point)?;
    if count.stop.is_some()
        || index.is_some_and(|i| count.points[i].frames(settings.wave) == point.frames)
    {
        return Ok(count);
    }
    if !bound {
        log.append(&Event::Identity(digest))?;
    }
    let mut write = |count: &mut Count, event: Event| {
        log.append(&event)?;
        count.apply(event, settings)
    };
    let index = match index {
        Some(i) => i,
        None => {
            write(&mut count, Event::Point(point))?;
            count.points.len() - 1
        }
    };
    while count.points[index].frames(settings.wave) < point.frames {
        let first = count.points[index].frames(settings.wave);
        let calls = count.next_calls(settings, point.frames - first);
        let batch = Batch::new(settings, started, first, calls)?;
        let core_seconds = |end: Duration| (end - started).as_secs_f64() * settings.workers as f64;
        let ready = clock();
        if let Some(reason) = count
            .ceiling(settings, calls)
            .or_else(|| (!batch.accepting(ready)).then_some(Stop::Setup))
        {
            let remaining = settings.core_hour_ceiling * 3600.0 - count.charged_seconds;
            let charge = core_seconds(ready + supervisor::RECEIPT)
                .min(settings.reserve())
                .min(remaining);
            let elapsed = if core_seconds(ready) > charge {
                core_seconds(ready)
            } else {
                write(
                    &mut count,
                    Event::Stop {
                        point,
                        reason,
                        overhead_seconds: charge,
                    },
                )?;
                core_seconds(clock())
            };
            if elapsed > charge {
                write(
                    &mut count,
                    Event::Overrun {
                        core_seconds: elapsed,
                    },
                )?;
            }
            break;
        }
        // The same absolute deadline covers preflight, this sync, exec, all
        // decoder construction, call claims, concurrent drain and collection.
        let result = (|| {
            write(
                &mut count,
                Event::Begin {
                    point,
                    first,
                    calls,
                },
            )?;
            if !batch.accepting(clock()) {
                return Err(supervisor::expired());
            }
            let decoded = execute(batch, &lock)?;
            if !batch.timely(clock()) || decoded.masks.is_empty() {
                return Err(supervisor::expired());
            }
            write(&mut count, Event::Result(decoded))?;
            let charge = core_seconds(clock() + supervisor::RECEIPT);
            if charge > settings.reserve() {
                return Err(supervisor::expired());
            }
            write(
                &mut count,
                Event::End {
                    core_seconds: charge,
                },
            )?;
            Ok(charge)
        })();
        let finished = clock();
        let elapsed = core_seconds(finished);
        if elapsed > settings.reserve() || result.as_ref().is_ok_and(|charge| elapsed > *charge) {
            write(
                &mut count,
                Event::Overrun {
                    core_seconds: elapsed,
                },
            )?;
        }
        result?;
        started = finished;
    }
    Ok(count)
}

fn decode<W: Calls>(
    pool: &mut [W],
    point: PointSpec,
    first: u64,
    calls: u64,
    settings: &Settings,
    observed: serde_json::Value,
    open: impl Fn() -> bool + Sync,
) -> io::Result<DecodedBatch> {
    let next = Mutex::new(0);
    let (mut done, routes) = std::thread::scope(|scope| {
        let handles: Vec<_> = pool
            .iter_mut()
            .map(|worker| {
                let (next, open) = (&next, &open);
                scope.spawn(move || {
                    let mut done = Vec::new();
                    let mut routes = BTreeSet::new();
                    loop {
                        let call = {
                            let mut next = next.lock().expect("call claims do not panic");
                            if *next == calls || !open() {
                                break;
                            }
                            let call = *next;
                            *next += 1;
                            call
                        };
                        let result =
                            worker.call(point, first + call * settings.call_batch as u64)?;
                        if result.masks.len() != settings.waves_per_call()
                            || result
                                .masks
                                .iter()
                                .any(|&mask| !ldpc::mask_fits(mask, settings.wave))
                        {
                            return Err(invalid("decoder returned invalid wave masks"));
                        }
                        done.push((call, result.masks));
                        routes.insert(result.routes);
                    }
                    Ok::<_, io::Error>((done, routes))
                })
            })
            .collect();
        let mut done = Vec::new();
        let mut routes = BTreeSet::new();
        let mut failure = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok((results, executed))) => {
                    done.extend(results);
                    routes.extend(executed);
                }
                Ok(Err(error)) => failure = Some(error),
                Err(_) => failure = Some(io::Error::other("a count worker panicked")),
            }
        }
        failure.map_or(Ok((done, routes)), Err)
    })?;
    done.sort_unstable_by_key(|(index, _)| *index);
    let mut masks = Vec::with_capacity(done.len() * settings.waves_per_call());
    for (_, result) in done {
        masks.extend(result);
    }
    Ok(DecodedBatch {
        masks,
        routes: routes.into_iter().collect(),
        observed,
    })
}

/// Returns a snapshot of the count's per-point summaries.
pub fn summary(directory: &Path, level: f64) -> io::Result<Vec<Summary>> {
    if !(0.0 < level && level < 1.0) {
        return Err(invalid("interval level must be between zero and one"));
    }
    let _lock = supervisor::fence(directory)?;
    let bytes = fs::read(directory.join(MANIFEST))?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    manifest.validate()?;
    let digest = Sha256Digest::of(&bytes);
    let (count, _) = Count::read(&directory.join(LOG), &manifest, &digest)?;
    Ok(count
        .points
        .iter()
        .map(|point| point.summary(manifest.settings.wave, level))
        .collect())
}

/// Reads the timing harness state before any campaign calibration or qualification.
pub fn check_clearance(
    state: &Path,
    stage: Stage,
    side: Side,
    code: &str,
    words: &[String; 3],
) -> io::Result<()> {
    if stage == Stage::Development {
        return Ok(());
    }
    let state: serde_json::Value = serde_json::from_slice(&fs::read(state)?)?;
    if state["clearance"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Ok(());
    }
    let words = words.join(" ");
    let named = state["codes"][code]["candidates"]
        .as_object()
        .is_some_and(|batches| {
            batches
                .values()
                .filter_map(serde_json::Value::as_array)
                .flatten()
                .any(|candidate| candidate.as_str() == Some(words.as_str()))
        });
    if side == Side::Aff3ct && named {
        return Ok(());
    }
    Err(invalid(
        "the price check after window 1 has no recorded clearance for this decoder",
    ))
}

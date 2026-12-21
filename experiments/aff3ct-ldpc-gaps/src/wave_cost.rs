//! Cost of the fixed-wave termination policy of the LDPC lane route
//! (`@/issue/f768c925`).
//!
//! A wave of [`LANES`] frames runs until its slowest frame terminates, and
//! both lane kernels process full registers in every iteration. For a
//! wave with per-frame iteration counts $t_l$ and $T = \max_l t_l$, the lanes
//! of terminated frames take $\sum_l (T - t_l)$ lane-iterations. [`WaveCounts`]
//! derives these counts from the outcomes the decoder reports.
//!
//! Per recorded bundle, one pinned worker times three arms on the AVX2 or
//! portable lane route, in rotating order over the same frames:
//!
//! - `in-order`: the bundle's frames in recorded order at the iteration cap;
//! - `sorted`: the same frames grouped retrospectively by iteration count,
//!   which minimises summed wave iterations for full waves;
//! - `zero-cap`: recorded order at a zero cap, a baseline for setup and
//!   output work including the terminal syndrome test of the channel bits.
//!
//! With $r$ the in-order over zero-cap time ratio and $q$ the terminated
//! share of lane-iterations, the constant-cost model assigns the share
//! $q (1 - 1/r)$ of an in-order call to terminated lanes. Per-iteration
//! syndrome work can depend on the active mask, and the terminal test can
//! differ at zero cap. The interval quantifies timing variation under the
//! model. The sorted arm times an oracle grouping under the same fixed-wave
//! policy and excludes the cost of obtaining the grouping.

use crate::arm::{observed_cpus, DecoderCase};
use crate::batch::{config, structured_corpus_code, BatchRoute, BatchWorker, LaneBackend};
use crate::bundle::{load_manifest, BundleManifest};
use crate::fast::erroneous_frames;
use crate::pool::pin_current_thread;
use crate::workload::Workload;
use experiments_common::{
    ExecutionLog, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord, Sha256Digest,
};
use gf2_coding::ldpc::LdpcCode;
use gf2_kernels_simd::ldpc_lanes::LANES;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::time::Instant;
use tuning_campaign_support::abtest::{
    bootstrap_seed, median, paired_bootstrap_speedup, BootstrapInterval, PairedObservation,
};

const EXECUTION_LOG: &str = "execution.jsonl";

/// Iteration counts of a batch decoded in consecutive waves of [`LANES`]
/// frames, the last wave holding the remainder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WaveCounts {
    pub frames: usize,
    pub waves: usize,
    /// $\sum_l t_l$ over every frame.
    pub frame_iterations: usize,
    /// $\sum_w T_w$, each wave's iterations being its slowest frame's.
    pub wave_iterations: usize,
    /// Lane-iterations of frames after they terminated:
    /// $\sum_w \sum_{l \in w} (T_w - t_l)$.
    pub terminated_lane_iterations: usize,
    /// Lane-iterations of the lanes an incomplete final wave leaves empty.
    pub idle_lane_iterations: usize,
}

impl WaveCounts {
    /// Counts of a batch whose frame `f` took `iterations[f]` iterations.
    #[must_use]
    pub fn of(iterations: &[usize]) -> Self {
        let mut counts = Self {
            frames: iterations.len(),
            waves: 0,
            frame_iterations: 0,
            wave_iterations: 0,
            terminated_lane_iterations: 0,
            idle_lane_iterations: 0,
        };
        for wave in iterations.chunks(LANES) {
            let slowest = wave.iter().copied().max().unwrap_or(0);
            let sum: usize = wave.iter().sum();
            counts.waves += 1;
            counts.frame_iterations += sum;
            counts.wave_iterations += slowest;
            counts.terminated_lane_iterations += slowest * wave.len() - sum;
            counts.idle_lane_iterations += slowest * (LANES - wave.len());
        }
        counts
    }

    /// The share of all lane-iterations that terminated frames take; zero
    /// for a batch that runs no iteration.
    #[must_use]
    pub fn terminated_share(&self) -> f64 {
        let lane_iterations = self.wave_iterations * LANES;
        if lane_iterations == 0 {
            0.0
        } else {
            self.terminated_lane_iterations as f64 / lane_iterations as f64
        }
    }

    /// Fractional lower bound on wave iterations at full lane utilization.
    /// Real schedules round up and pay for any lane refill.
    #[must_use]
    pub fn refill_wave_iterations(&self) -> f64 {
        self.frame_iterations as f64 / LANES as f64
    }
}

/// Frame indices ordered by ascending iteration count, ties in frame order.
#[must_use]
pub fn iteration_order(iterations: &[usize]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..iterations.len()).collect();
    order.sort_by_key(|&frame| iterations[frame]);
    order
}

/// The measurement's bundles, decoder settings and timing parameters. Every
/// field enters the configuration digest of the run identity, with the
/// manifests of the bundles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaveCostConfig {
    /// Bundle directory names under `<input root>/bundles`.
    pub bundles: Vec<String>,
    pub iteration_cap: usize,
    pub normalization: f32,
    /// Timed repetitions; each times every arm once, in rotating order.
    pub repetitions: usize,
    /// Calls of one arm in one repetition, each decoding every bundle frame.
    pub calls_per_repetition: usize,
    pub bootstrap_resamples: u32,
    /// Two-sided error rate of the bootstrap intervals.
    pub alpha: f64,
    pub seed: u64,
    /// An indication runs outside the benchmark window and states no result.
    pub indication: bool,
}

impl WaveCostConfig {
    /// The benchmark-window configuration: the story's recorded operating
    /// points of DVB-T2 normal rate 1/2 and NR BG1 lifting 384, flooding
    /// normalized min-sum 0.75 with syndrome stopping at cap 50.
    #[must_use]
    pub fn window() -> Self {
        Self {
            bundles: vec![
                "dvb-t2-r12-waterfall".to_owned(),
                "nr-bg1-z384-mother".to_owned(),
            ],
            iteration_cap: crate::fast::ITERATION_CAP as usize,
            normalization: crate::fast::NORMALIZATION,
            repetitions: 41,
            calls_per_repetition: 1,
            bootstrap_resamples: 10_000,
            alpha: 0.05,
            seed: 0xf768_c925,
            indication: false,
        }
    }

    /// [`Self::window`] with fewer repetitions, as an indication.
    #[must_use]
    pub fn indication() -> Self {
        Self {
            repetitions: 11,
            indication: true,
            ..Self::window()
        }
    }
}

/// A timed arm; the discriminant is its slot in a repetition's rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    InOrder,
    Sorted,
    ZeroCap,
}

const ARMS: [Arm; 3] = [Arm::InOrder, Arm::Sorted, Arm::ZeroCap];

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Self::InOrder => "in-order",
            Self::Sorted => "sorted",
            Self::ZeroCap => "zero-cap",
        }
    }
}

/// A ratio of median call times with its bootstrap interval and the share of
/// an in-order call on terminated lanes it implies.
#[derive(Debug, Serialize)]
struct Share {
    estimate: f64,
    lower: f64,
    upper: f64,
}

impl Share {
    /// $q (1 - 1/r)$ at each end of the interval of $r$; increasing in $r$.
    fn on_terminated_lanes(share: f64, ratio: &BootstrapInterval) -> Self {
        let at = |r: f64| share * (1.0 - 1.0 / r);
        Self {
            estimate: at(ratio.estimate),
            lower: at(ratio.lower),
            upper: at(ratio.upper),
        }
    }

    /// The sorted over in-order time the linear model predicts from $r$:
    /// $1/r + (1 - 1/r) \sum T_{sorted} / \sum T_{in-order}$, inverted to the
    /// in-order over sorted ratio; increasing in $r$ for a wave-iteration
    /// ratio below one.
    fn predicted_sorted_ratio(wave_ratio: f64, ratio: &BootstrapInterval) -> Self {
        let at = |r: f64| 1.0 / (1.0 / r + (1.0 - 1.0 / r) * wave_ratio);
        Self {
            estimate: at(ratio.estimate),
            lower: at(ratio.lower),
            upper: at(ratio.upper),
        }
    }
}

/// One bundle's counts, timings and derived quantities.
#[derive(Debug, Serialize)]
struct CellResult {
    bundle: String,
    manifest: BundleManifest,
    lane_backend: String,
    cpu: u32,
    frame_errors: usize,
    in_order: WaveCounts,
    sorted: WaveCounts,
    ideal_refill_wave_iteration_lower_bound: f64,
    arms: Vec<&'static str>,
    /// `ns_per_call[a][i]`: arm `a` in timed repetition `i`.
    ns_per_call: Vec<Vec<u64>>,
    median_ns_per_call: Vec<f64>,
    /// In-order over zero-cap time.
    in_order_over_zero_cap: BootstrapInterval,
    /// In-order over sorted time.
    in_order_over_sorted: BootstrapInterval,
    /// Model estimate and timing interval for the share attributed to terminated lanes.
    modeled_terminated_share_of_call: Share,
    /// Model point estimate for the difference of medians times the terminated share.
    modeled_terminated_ns_per_call: f64,
    predicted_in_order_over_sorted: Share,
}

fn paired(ns: &[Vec<u64>], baseline: Arm, candidate: Arm) -> Vec<PairedObservation> {
    ns[baseline as usize]
        .iter()
        .zip(&ns[candidate as usize])
        .map(|(&b, &c)| PairedObservation {
            baseline_ns_per_call: b as f64,
            candidate_ns_per_call: c as f64,
        })
        .collect()
}

/// The recorded workload of `bundle` in `dir`, checked against `manifest`
/// and to hold whole lane waves.
pub(crate) fn load(
    dir: &Path,
    bundle: &str,
    manifest: &BundleManifest,
) -> Result<Workload, String> {
    let workload = Workload::load(&DecoderCase {
        bundle: dir.to_string_lossy().into_owned(),
        code: manifest.code.clone(),
        iteration_cap: crate::fast::ITERATION_CAP,
        normalization_factor: crate::fast::NORMALIZATION,
        syndrome_stopping: true,
        batch_size: manifest.frames as u32,
        quality_frames: 0,
        decisions_out: None,
    })?;
    if workload.manifest != *manifest {
        return Err(format!("{bundle}: bundle manifest changed during setup"));
    }
    if manifest.frames == 0 || !manifest.frames.is_multiple_of(LANES) {
        return Err(format!("{bundle}: the comparison requires full lane waves"));
    }
    Ok(workload)
}

/// The three arms' workers and frames of one batch, the in-order and sorted
/// arms checked to decode every frame alike.
pub struct ArmSet {
    workers: [BatchWorker; 3],
    in_order_llrs: Vec<f32>,
    sorted_llrs: Vec<f32>,
    /// Iteration count of each frame, in recorded order.
    pub iterations: Vec<usize>,
    /// Recorded frame index at each sorted position.
    pub order: Vec<usize>,
}

impl ArmSet {
    /// Builds the arms of `code` on `route` over the frames of
    /// `in_order_llrs`, `n` values per frame in recorded order, and decodes
    /// the in-order and sorted arms once, untimed.
    ///
    /// # Errors
    ///
    /// Returns construction errors of [`BatchWorker::new`], and an error when
    /// the sorted arm decodes a frame to another word or outcome than the
    /// in-order arm.
    ///
    /// # Panics
    ///
    /// Panics when `in_order_llrs` holds no whole number of frames.
    pub fn prepare(
        code: &LdpcCode,
        in_order_llrs: Vec<f32>,
        route: BatchRoute,
        cap: usize,
        normalization: f32,
    ) -> Result<Self, String> {
        let (n, k) = (code.n(), code.k());
        assert_eq!(in_order_llrs.len() % n, 0, "whole frames");
        let frames = in_order_llrs.len() / n;
        let decoder_config = config(normalization, true);
        let worker = |cap| BatchWorker::new(code, decoder_config, cap, frames, route);
        let mut workers = [worker(cap)?, worker(cap)?, worker(0)?];

        workers[Arm::InOrder as usize].decode_batch(&in_order_llrs);
        let in_order = &workers[Arm::InOrder as usize];
        let iterations: Vec<usize> = in_order.outcomes().iter().map(|o| o.iterations).collect();

        let order = iteration_order(&iterations);
        let sorted_llrs: Vec<f32> = order
            .iter()
            .flat_map(|&frame| &in_order_llrs[frame * n..(frame + 1) * n])
            .copied()
            .collect();
        workers[Arm::Sorted as usize].decode_batch(&sorted_llrs);
        let (in_order, sorted) = (
            &workers[Arm::InOrder as usize],
            &workers[Arm::Sorted as usize],
        );
        for (position, &frame) in order.iter().enumerate() {
            if sorted.outcomes()[position] != in_order.outcomes()[frame]
                || sorted.decisions[position * k..(position + 1) * k]
                    != in_order.decisions[frame * k..(frame + 1) * k]
            {
                return Err(format!(
                    "frame {frame} decodes differently at sorted position {position}"
                ));
            }
        }
        Ok(Self {
            workers,
            in_order_llrs,
            sorted_llrs,
            iterations,
            order,
        })
    }

    /// Information-window decisions of the in-order arm's last call, `k`
    /// bytes per frame.
    #[must_use]
    pub fn in_order_decisions(&self) -> &[u8] {
        &self.workers[Arm::InOrder as usize].decisions
    }

    fn call(&mut self, arm: Arm) {
        let llrs = match arm {
            Arm::Sorted => &self.sorted_llrs,
            Arm::InOrder | Arm::ZeroCap => &self.in_order_llrs,
        };
        self.workers[arm as usize].decode_batch(llrs);
    }

    /// Nanoseconds per call of each arm in each timed repetition, the arm
    /// order rotating by one slot per repetition after an untimed one.
    fn time(&mut self, repetitions: usize, calls: usize) -> Vec<Vec<u64>> {
        let mut ns = vec![Vec::with_capacity(repetitions); ARMS.len()];
        for repetition in 0..=repetitions {
            for slot in 0..ARMS.len() {
                let arm = ARMS[(repetition + slot) % ARMS.len()];
                let start = Instant::now();
                for _ in 0..calls {
                    self.call(arm);
                }
                let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                if repetition > 0 {
                    ns[arm as usize].push(elapsed / calls as u64);
                }
            }
        }
        ns
    }
}

fn measure(
    config: &WaveCostConfig,
    workload: &Workload,
    bundle: &str,
    backend: LaneBackend,
    cpu: u32,
) -> Result<CellResult, String> {
    let code = structured_corpus_code(workload)?;
    let mut arms = ArmSet::prepare(
        &code,
        workload.frames(0, workload.manifest.frames).to_vec(),
        BatchRoute::Lane(backend),
        config.iteration_cap,
        config.normalization,
    )?;
    let frame_errors = erroneous_frames(workload, arms.in_order_decisions());
    let in_order = WaveCounts::of(&arms.iterations);
    let sorted_iterations: Vec<usize> = arms.order.iter().map(|&f| arms.iterations[f]).collect();
    let sorted = WaveCounts::of(&sorted_iterations);

    let ns = arms.time(config.repetitions, config.calls_per_repetition);

    let interval = |baseline, candidate, key: &str| {
        paired_bootstrap_speedup(
            &paired(&ns, baseline, candidate),
            config.bootstrap_resamples,
            config.alpha,
            bootstrap_seed(config.seed, &format!("{bundle}/{key}")),
        )
        .map_err(|e| e.0)
    };
    let over_zero_cap = interval(Arm::InOrder, Arm::ZeroCap, "zero-cap")?;
    let over_sorted = interval(Arm::InOrder, Arm::Sorted, "sorted")?;
    let medians = ns
        .iter()
        .map(|arm| median(&mut arm.iter().map(|&ns| ns as f64).collect::<Vec<_>>()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.0)?;
    let share = Share::on_terminated_lanes(in_order.terminated_share(), &over_zero_cap);
    let modeled_terminated_ns_per_call = in_order.terminated_share()
        * (medians[Arm::InOrder as usize] - medians[Arm::ZeroCap as usize]);
    let wave_ratio = sorted.wave_iterations as f64 / in_order.wave_iterations as f64;
    Ok(CellResult {
        bundle: bundle.to_owned(),
        manifest: workload.manifest.clone(),
        lane_backend: format!("{backend:?}"),
        cpu,
        frame_errors,
        in_order,
        sorted,
        ideal_refill_wave_iteration_lower_bound: in_order.refill_wave_iterations(),
        arms: ARMS.iter().map(|arm| arm.name()).collect(),
        median_ns_per_call: medians,
        ns_per_call: ns,
        predicted_in_order_over_sorted: Share::predicted_sorted_ratio(wave_ratio, &over_zero_cap),
        in_order_over_zero_cap: over_zero_cap,
        in_order_over_sorted: over_sorted,
        modeled_terminated_share_of_call: share,
        modeled_terminated_ns_per_call,
    })
}

/// Runs or resumes the measurement of `config` over the bundles under
/// `input_root`, with its execution log in `out_dir`, skipping bundles the
/// log records as complete. The calling thread stays pinned to its first
/// observed CPU. Completed diagnostics are also written to `report`.
///
/// # Errors
///
/// Returns bundle, decoding-agreement, pinning and I/O failures, and refuses
/// a log of another run identity, configuration or input.
pub fn run(
    config: &WaveCostConfig,
    input_root: &Path,
    out_dir: &Path,
    root: &RepositoryRoot,
    report: &mut impl Write,
) -> Result<(), String> {
    let bundles_dir = input_root.join("bundles");
    let manifests = load_manifests(&bundles_dir, &config.bundles)?;
    let mut session = Session::open(
        config,
        &manifests,
        config.seed,
        config.indication,
        &out_dir.join(EXECUTION_LOG),
        root,
    )?;
    let (backend, cpu) = (session.backend, session.cpu);
    for (bundle, manifest) in config.bundles.iter().zip(&manifests) {
        if session.completed.contains(bundle) {
            continue;
        }
        let workload = load(&bundles_dir.join(bundle), bundle, manifest)?;
        let result = measure(config, &workload, bundle, backend, cpu)?;
        session.complete(bundle, &result)?;
        let mode = if config.indication {
            "indication"
        } else {
            "window diagnostic"
        };
        let share = &result.modeled_terminated_share_of_call;
        let sorted = &result.in_order_over_sorted;
        writeln!(
            report,
            "{mode} on {} CPU {cpu}, {bundle} ({} paired repetitions): modeled terminated-lane share {:.4} [{:.4}, {:.4}], in-order over oracle-sorted {:.4} [{:.4}, {:.4}]",
            session.host, sorted.pairs, share.estimate, share.lower, share.upper,
            sorted.estimate, sorted.lower, sorted.upper,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The manifests of `bundles` under `bundles_dir`.
pub(crate) fn load_manifests(
    bundles_dir: &Path,
    bundles: &[String],
) -> Result<Vec<BundleManifest>, String> {
    bundles
        .iter()
        .map(|bundle| load_manifest(&bundles_dir.join(bundle)).map_err(|e| e.to_string()))
        .collect()
}

/// A run's pinned worker, lane backend and host, with its execution log and
/// the bundles the log records as complete.
pub(crate) struct Session {
    log: ExecutionLog,
    pub completed: BTreeSet<String>,
    pub cpu: u32,
    pub backend: LaneBackend,
    pub host: String,
}

impl Session {
    /// Pins the calling thread to its first observed CPU and opens the log at
    /// `log_path` under the run identity of `config`, `manifests`, the host,
    /// the CPU and the lane backend. A run that is no indication requires
    /// the AVX2 backend.
    ///
    /// # Errors
    ///
    /// Returns pinning, backend and I/O failures, and refuses a log of
    /// another run identity or configuration.
    pub(crate) fn open(
        config: &impl Serialize,
        manifests: &[BundleManifest],
        seed: u64,
        indication: bool,
        log_path: &Path,
        root: &RepositoryRoot,
    ) -> Result<Self, String> {
        let cpu = *observed_cpus()
            .first()
            .ok_or("the process observes no CPU")?;
        if pin_current_thread(cpu)? != [cpu] {
            return Err(format!("the worker is not pinned to CPU {cpu}"));
        }
        let backend = LaneBackend::detected();
        if !indication && backend != LaneBackend::Avx2 {
            return Err("the window configuration requires the AVX2 lane backend".to_owned());
        }
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
        let configuration = json!({
            "configuration": config,
            "inputs": manifests,
            "hostname": host,
            "cpu": cpu,
            "lane_backend": format!("{backend:?}"),
        });
        let digest = Sha256Digest::of(
            &serde_json::to_vec(&configuration).expect("the configuration serializes"),
        );
        let record = RunRecord::observe(
            root,
            digest,
            seed,
            RngIdentity {
                algorithm: RngAlgorithm::Xoshiro256StarStar,
                version: "tuning-campaign-support abtest".to_owned(),
            },
        )
        .map_err(|e| e.to_string())?;
        let (log, completed) = open_log(log_path, record, configuration)?;
        Ok(Self {
            log,
            completed,
            cpu,
            backend,
            host,
        })
    }

    /// Appends the completion of `bundle` with its `result`.
    ///
    /// # Errors
    ///
    /// Returns serialization and I/O failures.
    pub(crate) fn complete(&mut self, bundle: &str, result: &impl Serialize) -> Result<(), String> {
        self.log
            .append(&Event::Completed {
                bundle: bundle.to_owned(),
                result: serde_json::to_value(result).map_err(|e| e.to_string())?,
            })
            .map_err(|e| e.to_string())?;
        self.completed.insert(bundle.to_owned());
        Ok(())
    }
}

/// A record of the execution log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Start {
        record: Box<RunRecord>,
        configuration: Value,
    },
    Completed {
        bundle: String,
        result: Value,
    },
}

/// Opens the log at `path` and returns it with the bundles it records as
/// complete, appending the start record to a new log.
///
/// # Errors
///
/// Refuses a log whose start record names another run identity or
/// configuration, or where a completion precedes a start record. Returns
/// I/O failures.
fn open_log(
    path: &Path,
    record: RunRecord,
    configuration: Value,
) -> Result<(ExecutionLog, BTreeSet<String>), String> {
    let mut log = ExecutionLog::open(path).map_err(|e| e.to_string())?;
    let events: Vec<Event> = ExecutionLog::read(path).map_err(|e| e.to_string())?;
    let mut completed = BTreeSet::new();
    let mut started = false;
    for event in events {
        match event {
            Event::Start {
                record: logged,
                configuration: logged_configuration,
            } => {
                if logged.identity != record.identity || logged_configuration != configuration {
                    return Err(
                        "the execution log belongs to another run identity or configuration".into(),
                    );
                }
                started = true;
            }
            Event::Completed { bundle, .. } => {
                if !started {
                    return Err(format!("completion of {bundle} precedes the run identity"));
                }
                completed.insert(bundle);
            }
        }
    }
    if !started {
        log.append(&Event::Start {
            record: Box::new(record),
            configuration,
        })
        .map_err(|e| e.to_string())?;
    }
    Ok((log, completed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(seed: u64) -> RunRecord {
        let root = RepositoryRoot::containing(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        RunRecord::observe(
            &root,
            Sha256Digest::of(b"configuration"),
            seed,
            RngIdentity {
                algorithm: RngAlgorithm::Xoshiro256StarStar,
                version: "test".to_owned(),
            },
        )
        .unwrap()
    }

    #[test]
    fn a_resumed_log_skips_completed_bundles_and_refuses_another_run() {
        let dir = std::env::temp_dir().join(format!("fixed-wave-cost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(EXECUTION_LOG);
        let configuration = json!({ "bundles": ["a", "b"] });
        let (mut log, completed) = open_log(&path, record(1), configuration.clone()).unwrap();
        assert!(completed.is_empty());
        log.append(&Event::Completed {
            bundle: "a".to_owned(),
            result: Value::Null,
        })
        .unwrap();
        drop(log);
        let (log, completed) = open_log(&path, record(1), configuration.clone()).unwrap();
        assert_eq!(completed, BTreeSet::from(["a".to_owned()]));
        drop(log);
        for (seed, other) in [(2, configuration), (1, json!({ "bundles": ["a"] }))] {
            assert!(open_log(&path, record(seed), other)
                .err()
                .unwrap()
                .contains("another run identity or configuration"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_orphan_completion_cannot_skip_a_bundle() {
        let dir = std::env::temp_dir().join(format!("fixed-wave-orphan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(EXECUTION_LOG);
        let mut log = ExecutionLog::open(&path).unwrap();
        log.append(&Event::Completed {
            bundle: "a".to_owned(),
            result: Value::Null,
        })
        .unwrap();
        drop(log);
        let rejected = open_log(&path, record(1), json!({"bundles": ["a"]})).is_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(rejected);
    }

    #[test]
    fn counts_of_hand_built_waves() {
        // Two full waves and a final wave of two frames.
        let iterations = [
            1, 1, 1, 1, 1, 1, 1, 9, //
            3, 3, 3, 3, 3, 3, 3, 3, //
            2, 5,
        ];
        let counts = WaveCounts::of(&iterations);
        assert_eq!(counts.frames, 18);
        assert_eq!(counts.waves, 3);
        assert_eq!(counts.frame_iterations, 16 + 24 + 7);
        assert_eq!(counts.wave_iterations, 9 + 3 + 5);
        assert_eq!(counts.terminated_lane_iterations, 7 * (9 - 1) + 3);
        assert_eq!(counts.idle_lane_iterations, 6 * 5);
        assert_eq!(counts.terminated_share(), 59.0 / (17.0 * 8.0));
        assert_eq!(counts.refill_wave_iterations(), 47.0 / 8.0);
    }

    #[test]
    fn counts_of_no_frames_and_of_a_zero_cap() {
        assert_eq!(WaveCounts::of(&[]).waves, 0);
        let zero = WaveCounts::of(&[0; 9]);
        assert_eq!((zero.waves, zero.wave_iterations), (2, 0));
        assert_eq!(zero.terminated_share(), 0.0);
    }

    #[test]
    fn iteration_order_is_stable_and_minimises_wave_iterations() {
        let iterations = [4, 1, 4, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 9];
        let order = iteration_order(&iterations);
        assert_eq!(&order[..3], &[1, 4, 5]);
        assert_eq!(&order[12..], &[3, 0, 2, 15]);
        let sorted: Vec<usize> = order.iter().map(|&f| iterations[f]).collect();
        assert_eq!(WaveCounts::of(&iterations).wave_iterations, 4 + 9);
        assert_eq!(WaveCounts::of(&sorted).wave_iterations, 1 + 9);
    }

    #[test]
    fn the_share_interval_follows_the_ratio_interval() {
        let ratio = BootstrapInterval {
            estimate: 2.0,
            lower: 1.6,
            upper: 2.5,
            confidence: 0.95,
            alpha: 0.05,
            resamples: 100,
            seed: 0,
            pairs: 3,
        };
        let share = Share::on_terminated_lanes(0.4, &ratio);
        assert_eq!(share.estimate, 0.2);
        assert!(share.lower < share.estimate && share.estimate < share.upper);
        let crossing_zero = Share::on_terminated_lanes(
            0.4,
            &BootstrapInterval {
                estimate: 1.0,
                lower: 0.8,
                upper: 1.2,
                ..ratio
            },
        );
        assert_eq!(crossing_zero.estimate, 0.0);
        assert!(crossing_zero.lower < 0.0 && crossing_zero.upper > 0.0);
        // Equal wave iterations predict equal times.
        let same = Share::predicted_sorted_ratio(1.0, &ratio);
        assert_eq!((same.lower, same.upper), (1.0, 1.0));
        let fewer = Share::predicted_sorted_ratio(0.5, &ratio);
        assert_eq!(fewer.estimate, 1.0 / (0.5 + 0.25));
    }
}

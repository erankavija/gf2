//! Complete-call cost of fixed lane waves against immediate refill
//! (`@/issue/f768c925`).
//!
//! On each recorded bundle one pinned worker times complete 128-frame calls
//! of three arms over the same frames:
//!
//! - `production`: the production lane batch decoder in fixed waves through
//!   [`BatchWorker`];
//! - `fixed-retire`: a [`PackedWorker`] keeping the wave barrier and
//!   emitting each frame on retirement;
//! - `fifo`: the same worker instance refilling each vacated lane at the
//!   next step.
//!
//! The arms share conversion, frame views, decoding and decision
//! extraction. Each [`Contrast`] is a separate paired pass with its own
//! warm-up calls and pair orders; a pair's signed difference is the first
//! arm's time less the second's. A full-width vector step serves active and
//! inactive lanes together, and refill also changes masks, syndrome visits,
//! memory order and drain, so the difference is the net time of the
//! scheduling choice, not a time of individual lanes.
//!
//! Before timing, every arm must reproduce the single-frame decoder's
//! per-frame outcomes and information decisions, and the packed schedules
//! its codewords and the offline earliest-free slot history. A mismatch
//! refuses the bundle before its first timed call; the timed calls are
//! checked again afterwards.

use crate::batch::{config as decoder_config, structured_corpus_code, BatchRoute, BatchWorker};
use crate::bundle::BundleManifest;
use crate::fast::erroneous_frames;
use crate::refill::{earliest_free, PackedWorker, Schedule, SlotCounts, Span, Trace};
use crate::wave_cost::{load, load_manifests, Session};
use experiments_common::RepositoryRoot;
use gf2_coding::ldpc::{LdpcCode, LdpcDecoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::DecodeIntoResult;
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::LANES;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::time::Instant;
use tuning_campaign_support::abtest::{
    bootstrap_seed, median, pair_orders, paired_bootstrap_signed_difference, ArmOrder,
    PairedObservation, SignedInterval,
};

const EXECUTION_LOG: &str = "execution.jsonl";

/// Bundle directory names and the code identities of the adopted comparison
/// family whose recorded inputs they hold.
const RECORDED: [(&str, &str); 2] = [
    ("dvb-t2-r12-waterfall", "dvb-t2-r12"),
    ("nr-bg1-z384-mother", "nr-bg1-z384"),
];

/// The comparison's bundles, decoder settings and pairing. Every field
/// enters the configuration digest of the run identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefillCostConfig {
    /// Bundle directory names.
    pub bundles: Vec<String>,
    pub iteration_cap: usize,
    pub normalization: f32,
    /// Excluded calls of each arm before a contrast's pairs.
    pub warmups: usize,
    /// Timed pairs per contrast and bundle, one call per arm.
    pub pairs: usize,
    pub bootstrap_resamples: u32,
    /// Two-sided error rate of the bootstrap intervals.
    pub alpha: f64,
    /// Root of the order and resampling seeds; the recorded inputs keep
    /// their own seed.
    pub seed: u64,
    /// An indication states no result.
    pub indication: bool,
}

impl RefillCostConfig {
    /// The stated-result configuration on the recorded operating points of
    /// `@/issue/c077a88b`: DVB-T2 normal rate 1/2 at $E_s/N_0 = -1.2$ dB and
    /// NR BG1 lifting 384 at $-4.3$ dB, flooding normalized min-sum 0.75,
    /// syndrome stopping, cap 50.
    #[must_use]
    pub fn window() -> Self {
        Self {
            bundles: RECORDED.iter().map(|(b, _)| (*b).to_owned()).collect(),
            iteration_cap: crate::fast::ITERATION_CAP as usize,
            normalization: crate::fast::NORMALIZATION,
            warmups: 1,
            pairs: 41,
            bootstrap_resamples: 10_000,
            alpha: 0.05,
            seed: 0xf768_c925,
            indication: false,
        }
    }

    /// [`Self::window`] with fewer pairs, as an indication.
    #[must_use]
    pub fn indication() -> Self {
        Self {
            pairs: 11,
            indication: true,
            ..Self::window()
        }
    }
}

/// A timed arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArmName {
    Production,
    FixedRetire,
    Fifo,
}

/// A paired comparison; differences are `first` less `second`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Contrast {
    pub name: &'static str,
    pub first: ArmName,
    pub second: ArmName,
}

/// The practical policy contrast in the same packed worker, then the
/// production contrast.
pub const CONTRASTS: [Contrast; 2] = [
    Contrast {
        name: "fixed-retire-minus-fifo",
        first: ArmName::FixedRetire,
        second: ArmName::Fifo,
    },
    Contrast {
        name: "production-minus-fifo",
        first: ArmName::Production,
        second: ArmName::Fifo,
    },
];

/// A worker that runs complete batch calls of one or more arms.
pub trait CompleteCall {
    /// Decodes the batch `llrs`, `n` values per frame, as `arm`.
    fn call(&mut self, arm: ArmName, llrs: &[f32]);
    /// Outcomes of the last call, in frame order.
    fn outcomes(&self) -> &[DecodeIntoResult];
    /// Information-window decisions of the last call, `k` bytes per frame.
    fn decisions(&self) -> &[u8];
}

impl CompleteCall for BatchWorker {
    fn call(&mut self, arm: ArmName, llrs: &[f32]) {
        debug_assert_eq!(arm, ArmName::Production);
        self.decode_batch(llrs);
    }
    fn outcomes(&self) -> &[DecodeIntoResult] {
        BatchWorker::outcomes(self)
    }
    fn decisions(&self) -> &[u8] {
        &self.decisions
    }
}

/// A worker and the arms it runs.
pub type TimedArm = (Vec<ArmName>, Box<dyn CompleteCall>);

/// One [`PackedWorker`] running both packed arms, without an observer.
pub struct PackedArms(pub PackedWorker);

impl CompleteCall for PackedArms {
    fn call(&mut self, arm: ArmName, llrs: &[f32]) {
        let schedule = match arm {
            ArmName::FixedRetire => Schedule::FixedRetire,
            ArmName::Fifo => Schedule::Fifo,
            ArmName::Production => unreachable!("production runs in its own worker"),
        };
        self.0.call(llrs, schedule, &mut ());
    }
    fn outcomes(&self) -> &[DecodeIntoResult] {
        &self.0.output().outcomes
    }
    fn decisions(&self) -> &[u8] {
        self.0.decisions()
    }
}

/// The single-frame decoder's per-frame results, in frame order.
pub struct Reference {
    pub words: Vec<BitVec>,
    pub outcomes: Vec<DecodeIntoResult>,
    /// The first `k` bits of each word.
    pub decisions: Vec<u8>,
}

impl Reference {
    /// Decodes each frame of `llrs` with the single-frame flooding decoder.
    #[must_use]
    pub fn decode(code: &LdpcCode, llrs: &[f32], cap: usize, alpha: f32) -> Self {
        let mut single = LdpcDecoder::with_config(code.clone(), decoder_config(alpha, true));
        let frames = Llr::from_f32_slice(llrs).chunks_exact(code.n());
        let mut words = Vec::with_capacity(frames.len());
        let mut outcomes = Vec::with_capacity(frames.len());
        for frame in frames {
            let mut word = BitVec::new();
            outcomes.push(single.decode_codeword_into(frame, cap, &mut word));
            words.push(word);
        }
        let decisions = words
            .iter()
            .flat_map(|word| (0..code.k()).map(move |bit| u8::from(word.get(bit))))
            .collect();
        Self {
            words,
            outcomes,
            decisions,
        }
    }

    /// The first frame on which `call`'s last outcomes or decisions differ.
    ///
    /// # Errors
    ///
    /// Names the frame after `arm`, which labels the call.
    pub fn check(&self, arm: &str, call: &dyn CompleteCall) -> Result<(), String> {
        let frames = self.outcomes.len();
        let k = self.decisions.len() / frames.max(1);
        if call.outcomes().len() != frames || call.decisions().len() != self.decisions.len() {
            return Err(format!("{arm}: the call holds another frame count"));
        }
        for frame in 0..frames {
            if call.outcomes()[frame] != self.outcomes[frame] {
                return Err(format!("{arm}: frame {frame} outcome differs"));
            }
            if call.decisions()[frame * k..(frame + 1) * k]
                != self.decisions[frame * k..(frame + 1) * k]
            {
                return Err(format!("{arm}: frame {frame} decisions differ"));
            }
        }
        Ok(())
    }
}

/// Lane-steps and syndrome visits of one packed schedule's verified call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ScheduleCounts {
    pub slots: SlotCounts,
    /// Check rows the per-step syndrome scans visited.
    pub active_syndrome_rows: usize,
}

/// Runs a traced call of `schedule` and checks its codewords and outcomes
/// against `reference`, its slot history and emission ticks against
/// [`earliest_free`], and the lane-step identity.
///
/// # Errors
///
/// Names the schedule and the first disagreement.
pub fn check_schedule(
    worker: &mut PackedWorker,
    llrs: &[f32],
    schedule: Schedule,
    reference: &Reference,
) -> Result<ScheduleCounts, String> {
    let frames = reference.outcomes.len();
    let mut trace = Trace::new(Span::Kernels, frames);
    worker.call(llrs, schedule, &mut trace);
    let out = worker.output();
    if out.outcomes != reference.outcomes || out.words != reference.words {
        return Err(format!("{schedule:?}: traced codewords or outcomes differ"));
    }
    let oracle = earliest_free(schedule, &reference.outcomes);
    if trace.history != oracle {
        return Err(format!(
            "{schedule:?}: slot history differs from the earliest-free schedule"
        ));
    }
    for (frame, emitted) in trace.emitted_at.iter().enumerate() {
        let last = oracle
            .iter()
            .rposition(|slots| slots.contains(&Some(frame)));
        // A zero-iteration frame occupies no step and is emitted at tick zero.
        if *emitted != Some(last.map_or(0, |tick| tick + 1)) {
            return Err(format!(
                "{schedule:?}: frame {frame} is not emitted on retirement"
            ));
        }
    }
    let slots = trace.counts;
    // Only a zero cap, which issues no step, scans at the wave's end.
    let wave_end_scans = if oracle.is_empty() {
        frames.div_ceil(LANES)
    } else {
        0
    };
    if trace.terminal_rows.len() != wave_end_scans
        || slots.steps != oracle.len()
        || LANES * slots.steps != slots.active + slots.held + slots.empty
        || slots.active
            != reference
                .outcomes
                .iter()
                .map(|o| o.iterations)
                .sum::<usize>()
    {
        return Err(format!("{schedule:?}: lane-step accounting differs"));
    }
    Ok(ScheduleCounts {
        slots,
        active_syndrome_rows: trace.active_rows.iter().sum(),
    })
}

/// One timed pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Pair {
    pub order: ArmOrder,
    pub first_ns: u64,
    pub second_ns: u64,
}

/// Median signed difference of the pairs run in one order.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct OrderSummary {
    pub order: ArmOrder,
    pub pairs: usize,
    pub median_difference_ns: Option<f64>,
}

/// A contrast's raw and summarized timings on one bundle. `baseline` in
/// [`ArmOrder`] is the contrast's first arm.
#[derive(Debug, Serialize)]
pub struct ContrastRecord {
    pub contrast: Contrast,
    pub order_seed: u64,
    pub bootstrap_seed: u64,
    /// Excluded calls, `[first, second]` each, in execution order.
    pub warmup_ns: Vec<[u64; 2]>,
    pub pairs: Vec<Pair>,
    /// `first_ns - second_ns` of each pair.
    pub differences_ns: Vec<i64>,
    pub median_first_ns: f64,
    pub median_second_ns: f64,
    /// Median signed difference and its paired percentile bootstrap interval.
    pub difference: SignedInterval,
    pub by_order: [OrderSummary; 2],
}

/// Times `contrast` over `arms`: `warmups` excluded calls of each arm, then
/// `pairs` pairs in seeded counterbalanced order. `clock` runs one call of
/// the named arm and returns its nanoseconds.
///
/// # Errors
///
/// Returns estimator errors.
///
/// # Panics
///
/// Panics when `arms` lacks an arm of `contrast`.
pub fn time_contrast(
    contrast: Contrast,
    arms: &mut [TimedArm],
    llrs: &[f32],
    config: &RefillCostConfig,
    bundle: &str,
    clock: &mut impl FnMut(ArmName, &mut dyn CompleteCall, &[f32]) -> u64,
) -> Result<ContrastRecord, String> {
    let mut run = |name: ArmName| {
        let worker = arms
            .iter_mut()
            .find(|(names, _)| names.contains(&name))
            .expect("the contrast's arms are present");
        clock(name, worker.1.as_mut(), llrs)
    };
    let key = format!("{bundle}/{}", contrast.name);
    let order_seed = bootstrap_seed(config.seed, &format!("{key}/order"));
    let resample_seed = bootstrap_seed(config.seed, &format!("{key}/bootstrap"));
    let warmup_ns = (0..config.warmups)
        .map(|_| [run(contrast.first), run(contrast.second)])
        .collect();
    let pairs: Vec<Pair> = pair_orders(order_seed, config.pairs)
        .into_iter()
        .map(|order| {
            let (first_ns, second_ns) = match order {
                ArmOrder::BaselineFirst => {
                    let first = run(contrast.first);
                    (first, run(contrast.second))
                }
                ArmOrder::CandidateFirst => {
                    let second = run(contrast.second);
                    (run(contrast.first), second)
                }
            };
            Pair {
                order,
                first_ns,
                second_ns,
            }
        })
        .collect();
    let observations: Vec<PairedObservation> = pairs
        .iter()
        .map(|pair| PairedObservation {
            baseline_ns_per_call: pair.first_ns as f64,
            candidate_ns_per_call: pair.second_ns as f64,
        })
        .collect();
    let difference = paired_bootstrap_signed_difference(
        &observations,
        config.bootstrap_resamples,
        config.alpha,
        resample_seed,
    )
    .map_err(|e| e.0)?;
    let differences_ns: Vec<i64> = pairs
        .iter()
        .map(|pair| pair.first_ns as i64 - pair.second_ns as i64)
        .collect();
    let by_order = [ArmOrder::BaselineFirst, ArmOrder::CandidateFirst].map(|order| {
        let mut values: Vec<f64> = pairs
            .iter()
            .zip(&differences_ns)
            .filter(|(pair, _)| pair.order == order)
            .map(|(_, &d)| d as f64)
            .collect();
        OrderSummary {
            order,
            pairs: values.len(),
            median_difference_ns: median(&mut values).ok(),
        }
    });
    let arm_median = |side: fn(&Pair) -> u64| {
        median(&mut pairs.iter().map(|p| side(p) as f64).collect::<Vec<_>>()).map_err(|e| e.0)
    };
    Ok(ContrastRecord {
        contrast,
        order_seed,
        bootstrap_seed: resample_seed,
        warmup_ns,
        median_first_ns: arm_median(|p| p.first_ns)?,
        median_second_ns: arm_median(|p| p.second_ns)?,
        pairs,
        differences_ns,
        difference,
        by_order,
    })
}

/// Checks one untimed call of every arm against `reference`, then times every
/// contrast and checks every worker's last timed call again.
///
/// # Errors
///
/// Refuses to time on the first mismatch of the untimed calls, and returns
/// a mismatch after timing and estimator errors.
pub fn compare(
    arms: &mut [TimedArm],
    reference: &Reference,
    llrs: &[f32],
    config: &RefillCostConfig,
    bundle: &str,
    clock: &mut impl FnMut(ArmName, &mut dyn CompleteCall, &[f32]) -> u64,
) -> Result<Vec<ContrastRecord>, String> {
    for (names, worker) in arms.iter_mut() {
        for &name in names.iter() {
            worker.call(name, llrs);
            reference
                .check(&format!("{name:?}"), worker.as_ref())
                .map_err(|e| format!("{bundle}: refusing to time: {e}"))?;
        }
    }
    let records = CONTRASTS
        .iter()
        .map(|&contrast| time_contrast(contrast, arms, llrs, config, bundle, clock))
        .collect::<Result<Vec<_>, _>>()?;
    for (names, worker) in arms.iter() {
        reference
            .check(&format!("{names:?}"), worker.as_ref())
            .map_err(|e| format!("{bundle}: after timing: {e}"))?;
    }
    Ok(records)
}

/// Nanoseconds of one call on the wall clock.
fn wall_clock(arm: ArmName, worker: &mut dyn CompleteCall, llrs: &[f32]) -> u64 {
    let start = Instant::now();
    worker.call(arm, llrs);
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// One bundle's checks, slot counts and timings.
#[derive(Debug, Serialize)]
struct BundleResult {
    /// `indication` or `window`.
    mode: &'static str,
    bundle: String,
    manifest: BundleManifest,
    lane_backend: String,
    cpu: u32,
    frames: usize,
    converged_frames: usize,
    frame_errors: usize,
    /// Production follows the fixed-retire slot history; its terminal
    /// rescans of every wave are not counted here.
    fixed_retire: ScheduleCounts,
    fifo: ScheduleCounts,
    contrasts: Vec<ContrastRecord>,
}

/// Checks the recorded bundle `bundle` against the adopted comparison family.
///
/// # Errors
///
/// Names the bundle and family on any difference.
pub fn check_family(
    bundle: &str,
    manifest: &BundleManifest,
    code: &LdpcCode,
) -> Result<(), String> {
    let family: serde_json::Value =
        serde_json::from_str(include_str!("../families/55c3e433-adopted-vs-aff3ct.json"))
            .map_err(|e| e.to_string())?;
    let id = RECORDED
        .iter()
        .find(|(b, _)| *b == bundle)
        .ok_or(format!("{bundle} is no recorded bundle of the comparison"))?
        .1;
    let contract = &family["codes"][id];
    let input = &contract["decoder_input"];
    let source = serde_json::to_value(manifest.codeword_source).map_err(|e| e.to_string())?;
    let agrees = contract["decoder_code"]["h_sha256"] == manifest.h_sha256.as_str()
        && input["llr_sha256"] == manifest.llrs_sha256.as_str()
        && input["snr_db"] == manifest.esn0_db
        && input["codeword_source"] == source
        && input["seed"] == manifest.seed
        && input["frames"] == manifest.frames
        && contract["decoder_code"]["n"] == code.n()
        && contract["decoder_code"]["k"] == code.k();
    if agrees {
        Ok(())
    } else {
        Err(format!("{bundle}: the bundle differs from family {id}"))
    }
}

/// Runs or resumes the comparison of `config` over the bundles in
/// `bundles_dir`, with its execution log in `out_dir`, skipping bundles the
/// log records as complete. Completed summaries are written to `report`.
///
/// # Errors
///
/// Returns bundle, agreement, pinning and I/O failures, and refuses a log of
/// another run identity or configuration.
pub fn run(
    config: &RefillCostConfig,
    bundles_dir: &Path,
    out_dir: &Path,
    root: &RepositoryRoot,
    report: &mut impl Write,
) -> Result<(), String> {
    let manifests = load_manifests(bundles_dir, &config.bundles)?;
    let mut session = Session::open(
        config,
        &manifests,
        config.seed,
        config.indication,
        &out_dir.join(EXECUTION_LOG),
        root,
    )?;
    let mode = if config.indication {
        "indication"
    } else {
        "window"
    };
    for (bundle, manifest) in config.bundles.iter().zip(&manifests) {
        if session.completed.contains(bundle) {
            continue;
        }
        let workload = load(&bundles_dir.join(bundle), bundle, manifest)?;
        let code = structured_corpus_code(&workload)?;
        check_family(bundle, manifest, &code)?;
        let llrs = workload.frames(0, manifest.frames);
        let (cap, alpha) = (config.iteration_cap, config.normalization);
        let reference = Reference::decode(&code, llrs, cap, alpha);
        let mut packed = PackedWorker::new(&code, manifest.frames, cap, alpha)?;
        let fixed_retire = check_schedule(&mut packed, llrs, Schedule::FixedRetire, &reference)
            .map_err(|e| format!("{bundle}: refusing to time: {e}"))?;
        let fifo = check_schedule(&mut packed, llrs, Schedule::Fifo, &reference)
            .map_err(|e| format!("{bundle}: refusing to time: {e}"))?;
        let production = BatchWorker::new(
            &code,
            decoder_config(alpha, true),
            cap,
            manifest.frames,
            BatchRoute::Lane(session.backend),
        )?;
        let mut arms: Vec<TimedArm> = vec![
            (vec![ArmName::Production], Box::new(production)),
            (
                vec![ArmName::FixedRetire, ArmName::Fifo],
                Box::new(PackedArms(packed)),
            ),
        ];
        let contrasts = compare(&mut arms, &reference, llrs, config, bundle, &mut wall_clock)?;
        let result = BundleResult {
            mode,
            bundle: bundle.clone(),
            manifest: manifest.clone(),
            lane_backend: format!("{:?}", session.backend),
            cpu: session.cpu,
            frames: manifest.frames,
            converged_frames: reference.outcomes.iter().filter(|o| o.converged).count(),
            frame_errors: erroneous_frames(&workload, &reference.decisions).len(),
            fixed_retire,
            fifo,
            contrasts,
        };
        session.complete(bundle, &result)?;
        for record in &result.contrasts {
            let d = &record.difference;
            writeln!(
                report,
                "{mode} on {} CPU {}, {bundle}, {}: median signed difference {:.0} ns per call [{:.0}, {:.0}] over {} pairs; medians {:.0} and {:.0} ns",
                session.host, session.cpu, record.contrast.name, d.estimate, d.lower, d.upper,
                d.pairs, record.median_first_ns, record.median_second_ns,
            )
            .map_err(|e| e.to_string())?;
        }
        writeln!(
            report,
            "{mode} {bundle} slots: fixed-retire {:?}, fifo {:?}",
            result.fixed_retire, result.fifo
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// An arm that replays fixed results and counts its calls.
    struct Scripted {
        outcomes: Vec<DecodeIntoResult>,
        decisions: Vec<u8>,
        calls: Rc<Cell<usize>>,
    }

    impl CompleteCall for Scripted {
        fn call(&mut self, _arm: ArmName, _llrs: &[f32]) {
            self.calls.set(self.calls.get() + 1);
        }
        fn outcomes(&self) -> &[DecodeIntoResult] {
            &self.outcomes
        }
        fn decisions(&self) -> &[u8] {
            &self.decisions
        }
    }

    fn reference() -> Reference {
        let outcomes = (1..=3)
            .map(|iterations| DecodeIntoResult {
                iterations,
                converged: true,
                syndrome_check_passed: true,
                queries: None,
            })
            .collect();
        Reference {
            words: Vec::new(),
            outcomes,
            decisions: vec![0, 1, 1, 0, 1, 1],
        }
    }

    fn arms(reference: &Reference, corrupt: Option<ArmName>) -> (Vec<TimedArm>, Rc<Cell<usize>>) {
        let calls = Rc::new(Cell::new(0));
        let arms = [ArmName::Production, ArmName::FixedRetire, ArmName::Fifo]
            .into_iter()
            .map(|name| {
                let mut decisions = reference.decisions.clone();
                if corrupt == Some(name) {
                    decisions[5] ^= 1;
                }
                let arm: Box<dyn CompleteCall> = Box::new(Scripted {
                    outcomes: reference.outcomes.clone(),
                    decisions,
                    calls: Rc::clone(&calls),
                });
                (vec![name], arm)
            })
            .collect();
        (arms, calls)
    }

    fn config() -> RefillCostConfig {
        RefillCostConfig {
            pairs: 7,
            warmups: 2,
            bootstrap_resamples: 200,
            ..RefillCostConfig::indication()
        }
    }

    #[test]
    fn a_mismatching_arm_is_refused_before_any_timed_call() {
        let reference = reference();
        for corrupt in [ArmName::Production, ArmName::FixedRetire, ArmName::Fifo] {
            let (mut arms, calls) = arms(&reference, Some(corrupt));
            let mut clocked = 0;
            let error = compare(
                &mut arms,
                &reference,
                &[],
                &config(),
                "b",
                &mut |name, arm, llrs| {
                    clocked += 1;
                    arm.call(name, llrs);
                    1
                },
            )
            .unwrap_err();
            assert!(error.contains("refusing to time"), "{error}");
            assert!(error.contains(&format!("{corrupt:?}: frame 2")), "{error}");
            assert_eq!(clocked, 0);
            assert!(calls.get() <= 3);
        }
    }

    #[test]
    fn a_changed_outcome_or_frame_count_is_a_mismatch() {
        let reference = reference();
        let (arms, _) = arms(&reference, None);
        assert_eq!(reference.check("Fifo", arms[2].1.as_ref()), Ok(()));
        let mut outcomes = reference.outcomes.clone();
        outcomes[1].iterations += 1;
        let changed = Scripted {
            outcomes,
            decisions: reference.decisions.clone(),
            calls: Rc::default(),
        };
        assert_eq!(
            reference.check("Fifo", &changed),
            Err("Fifo: frame 1 outcome differs".to_owned())
        );
        let short = Scripted {
            outcomes: reference.outcomes[..2].to_vec(),
            decisions: reference.decisions[..4].to_vec(),
            calls: Rc::default(),
        };
        assert!(reference.check("Fifo", &short).is_err());
    }

    #[test]
    fn timings_are_accounted_per_contrast_pair_and_order() {
        let reference = reference();
        let (mut arms, calls) = arms(&reference, None);
        let config = config();
        // Production, fixed retire and FIFO take 300, 250 and 200 units; the
        // second call of a warm-up or pair takes 7 more.
        let mut log: Vec<ArmName> = Vec::new();
        let mut clock = |name: ArmName, arm: &mut dyn CompleteCall, llrs: &[f32]| {
            arm.call(name, llrs);
            let second = log.len() % 2 == 1;
            log.push(name);
            let base = match name {
                ArmName::Production => 300,
                ArmName::FixedRetire => 250,
                ArmName::Fifo => 200,
            };
            base + if second { 7 } else { 0 }
        };
        let records = compare(&mut arms, &reference, &[], &config, "b", &mut clock).unwrap();
        let per_contrast = 2 * (config.warmups + config.pairs);
        assert_eq!(log.len(), CONTRASTS.len() * per_contrast);
        assert_eq!(calls.get(), 3 + log.len());
        for (index, (record, contrast)) in records.iter().zip(CONTRASTS).enumerate() {
            let effect: i64 = [50, 100][index];
            assert_eq!(record.contrast, contrast);
            assert_eq!(record.warmup_ns.len(), config.warmups);
            assert_eq!(record.pairs.len(), config.pairs);
            let orders: Vec<ArmOrder> = record.pairs.iter().map(|p| p.order).collect();
            assert_eq!(orders, pair_orders(record.order_seed, config.pairs));
            for (pair, &difference) in record.pairs.iter().zip(&record.differences_ns) {
                let shift = match pair.order {
                    ArmOrder::BaselineFirst => -7,
                    ArmOrder::CandidateFirst => 7,
                };
                assert_eq!(difference, effect + shift);
            }
            for summary in record.by_order {
                let shift = match summary.order {
                    ArmOrder::BaselineFirst => -7.0,
                    ArmOrder::CandidateFirst => 7.0,
                };
                assert_eq!(summary.median_difference_ns, Some(effect as f64 + shift));
            }
            let counts = record.by_order.map(|o| o.pairs);
            assert_eq!(counts.iter().sum::<usize>(), config.pairs);
            assert!(counts[0].abs_diff(counts[1]) <= 1);
            let d = record.difference;
            assert_eq!(d.pairs, config.pairs);
            assert_eq!(d.seed, record.bootstrap_seed);
            assert_ne!(record.order_seed, record.bootstrap_seed);
            let (low, high) = (effect as f64 - 7.0, effect as f64 + 7.0);
            assert!(d.estimate == low || d.estimate == high);
            assert!(
                low <= d.lower && d.lower <= d.estimate && d.estimate <= d.upper && d.upper <= high
            );
        }
        // Each pair's calls run in its recorded order after the warm-ups.
        let timed = &log[2 * config.warmups..per_contrast];
        for (pair, calls) in records[0].pairs.iter().zip(timed.chunks(2)) {
            let expected = match pair.order {
                ArmOrder::BaselineFirst => [ArmName::FixedRetire, ArmName::Fifo],
                ArmOrder::CandidateFirst => [ArmName::Fifo, ArmName::FixedRetire],
            };
            assert_eq!(calls, expected);
        }
    }

    #[test]
    fn packed_schedules_pass_the_gate_and_a_changed_reference_fails_it() {
        if gf2_coding::ldpc::LaneBackend::detected() != gf2_coding::ldpc::LaneBackend::Avx2 {
            return;
        }
        // Frames 0 and 9 fail through the cap; the others pass on the first step.
        let code = LdpcCode::from_edges(1, 2, &[(0, 0)]);
        let count = LANES + 3;
        let mut llrs: Vec<f32> = (1..=count).flat_map(|i| [1.0, i as f32]).collect();
        llrs[0] = -1.0;
        llrs[18] = -1.0;
        let (cap, alpha) = (6, 0.75);
        let mut reference = Reference::decode(&code, &llrs, cap, alpha);
        let mut worker = PackedWorker::new(&code, count, cap, alpha).unwrap();
        let fixed = check_schedule(&mut worker, &llrs, Schedule::FixedRetire, &reference).unwrap();
        let fifo = check_schedule(&mut worker, &llrs, Schedule::Fifo, &reference).unwrap();
        assert_eq!(fixed.slots.steps, 2 * cap);
        assert_eq!(fixed.slots.held, (LANES - 1) * (cap - 1) + 2 * (cap - 1));
        assert_eq!(fixed.slots.empty, (LANES - 3) * cap);
        assert_eq!((fifo.slots.steps, fifo.slots.held), (cap + 1, 0));
        assert_eq!(fixed.slots.active, fifo.slots.active);
        reference.outcomes[4].iterations += 1;
        let error = check_schedule(&mut worker, &llrs, Schedule::Fifo, &reference).unwrap_err();
        assert!(error.starts_with("Fifo:"), "{error}");
    }
}

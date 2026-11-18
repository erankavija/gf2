//! Fresh benchmark run records, resume facts and child quality checks.

use crate::abtest::{wilson_interval_95, ArmOrder, BootstrapInterval, Decision, Margins};
use crate::host::{CoreArm, HostObservation};
use crate::journal::{JournalEvent, JournalRecord, ResumeIdentity};
use crate::protocol::{
    ArtifactPin, BuildIdentity, CacheState, CellRole, DecoderCell, Normalization, Precision,
    ReceiptLabel, Schedule, SharedSettings, Stopping, FROZEN_PROTOCOL_VERSION,
};
use crate::provenance::ProducingSnapshot;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// File name of the receipt inside its directory.
pub const RECEIPT_FILE: &str = "receipt.json";
/// Execution log copied beside the receipt.
pub const LOG_FILE: &str = "execution.log";
/// Checkpoint directory copied beside the receipt.
pub const CHECKPOINT_DIR: &str = "checkpoints";
/// Exact runner plan copied beside the receipt.
pub const PLAN_FILE: &str = "plan.json";
/// Expected bootstrap draws each tail of a non-exploratory interval needs (P-20).
pub const MIN_TAIL_DRAWS: f64 = 20.0;

/// Whether `resamples` bootstrap draws leave [`MIN_TAIL_DRAWS`] expected draws
/// in each tail at the per-comparison `corrected_alpha` (P-20).
#[must_use]
pub fn tail_supported(resamples: u32, corrected_alpha: f64) -> bool {
    f64::from(resamples) * corrected_alpha / 2.0 >= MIN_TAIL_DRAWS
}

/// Source identity at measurement time.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    /// Source revision used for rebuilding; informational on resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub revision: String,
    /// Digests of producing code and build inputs.
    pub producing: ProducingSnapshot,
}

/// Complete semantic inputs frozen in the opening campaign journal record.
///
/// The runner uses this type for cross-session comparison.
/// Source-control revision strings remain
/// informational and are excluded from semantic comparison.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignFacts {
    /// Versioned complete premeasurement host observation; only material fields bind resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostObservation>,
    /// Versioned immutable ledger prefix including this campaign's reservation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_ledger: Option<ArtifactPin>,
    pub plan_sha256: String,
    pub identity: ResumeIdentity,
    pub protocol: ArtifactPin,
    pub contract: ArtifactPin,
    pub addendum: ArtifactPin,
    pub source: SourceIdentity,
    pub toolchain: String,
    pub settings: SharedSettings,
    pub settings_deviation: bool,
    pub arms: BTreeMap<String, ArmRecord>,
}

/// Lock evidence observed inside the wrapper.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockRecord {
    pub lock_path: String,
    pub holder_pid: u32,
    pub observation: String,
    /// Launcher label; protocol versions 1 and 2 require it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wrapper: String,
}

/// Worker report of the runner process.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReport {
    pub environment_rayon_threads: Option<String>,
    pub runner_threads: u32,
}

/// Execution log identity beside the receipt.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogRecord {
    pub path: String,
    pub sha256: String,
    pub sessions: u32,
    pub resumed: bool,
}

/// Checkpoint manifest identity beside the receipt.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointRecord {
    pub manifest_path: String,
    pub manifest_sha256: String,
}

/// Tuning profile an arm selected.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TuningProfilePin {
    pub id: String,
    pub sha256: String,
}

/// One arm's build and launch identity.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArmRecord {
    pub build: BuildIdentity,
    pub description: String,
    pub executable_path: String,
    pub executable_sha256: String,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub rustflags: Option<String>,
    pub tuning_profile: Option<TuningProfilePin>,
}

/// One untrimmed timing window reported by an arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRecord {
    pub calls: u64,
    pub elapsed_ns: u64,
}

impl WindowRecord {
    /// Mean nanoseconds of one call over the window; not finite when `calls` is zero.
    pub fn ns_per_call(self) -> f64 {
        self.elapsed_ns as f64 / self.calls as f64
    }
}

/// Setup and conversion costs an arm reports separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConversionCosts {
    pub setup_ns: u64,
    pub pack_ns: u64,
    pub unpack_ns: u64,
    pub batch_fill_ns: u64,
    pub dispatch_ns: u64,
}

/// Decoder settings an arm reports it actually used.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecoderArmSettings {
    pub precision: Precision,
    pub schedule: Schedule,
    pub normalization: Normalization,
    pub iteration_cap: u32,
    pub stopping: Stopping,
    pub batch_size: u32,
}

/// Iteration distribution over decoded frames.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IterationDistribution {
    pub mean: f64,
    pub p50: u32,
    pub p90: u32,
    pub max: u32,
}

/// Quality an arm measured on the declared input.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArmQuality {
    /// Versioned information-bit errors in each independent frame, in frozen input order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_bit_errors: Vec<u64>,
    pub frames: u64,
    pub frame_errors: u64,
    pub bits: u64,
    pub bit_errors: u64,
    pub fer: f64,
    pub fer_interval: [f64; 2],
    pub ber: f64,
    pub ber_interval: [f64; 2],
    /// Interval method identifier; version 1 fixes `wilson-95`.
    pub interval_method: String,
    pub iterations: IterationDistribution,
    pub memory_bytes: u64,
    pub latency_ns_p50: u64,
    pub settings: DecoderArmSettings,
}

impl ArmQuality {
    /// Compares exact decoder evidence on the frozen frames, excluding process
    /// memory and latency diagnostics that can vary across fresh executions.
    /// Both diagnostics remain recorded in each execution and its checkpoint.
    pub fn same_decoder_evidence(&self, other: &Self) -> bool {
        self.frame_bit_errors == other.frame_bit_errors
            && self.frames == other.frames
            && self.frame_errors == other.frame_errors
            && self.bits == other.bits
            && self.bit_errors == other.bit_errors
            && self.fer == other.fer
            && self.fer_interval == other.fer_interval
            && self.ber == other.ber
            && self.ber_interval == other.ber_interval
            && self.interval_method == other.interval_method
            && self.iterations == other.iterations
            && self.settings == other.settings
    }
}

/// One fresh execution of an arm.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionRecord {
    /// Versioned decoder evidence retained from the actual child response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<ArmQuality>,
    /// Versioned protocol records whether the workload ran before its first timing window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated: Option<bool>,
    pub arm: String,
    pub pid: u32,
    pub windows: Vec<WindowRecord>,
    /// Median of the windows' nanoseconds per call.
    pub ns_per_call: f64,
    pub cache_state_applied: CacheState,
    pub workers_observed: u32,
    /// CPU affinity the arm observed for itself at runtime.
    pub cpus_observed: Vec<u32>,
    pub selected_path: Option<String>,
    pub conversion: Option<ConversionCosts>,
    pub elapsed_ns: u64,
}

/// One paired execution.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairRecord {
    pub index: u32,
    pub order: ArmOrder,
    pub baseline: ExecutionRecord,
    pub candidate: ExecutionRecord,
}

/// Whether a cell produced samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CellStatus {
    Measured,
    Unavailable,
}

/// The runner's own statistical claim for a cell: the speedup interval of
/// every measured cell and, once the family's margins resolve, their decision.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CellClaim {
    pub interval: BootstrapInterval,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margins: Option<Margins>,
}

/// Decoder quality of both arms.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecoderQualityRecord {
    pub baseline: ArmQuality,
    pub candidate: ArmQuality,
}

/// One cell of the receipt.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CellRecord {
    pub cell_id: String,
    /// Checkpoint key; unique per campaign.
    pub key: String,
    pub role: CellRole,
    pub baseline_arm: String,
    pub candidate_arm: String,
    pub core_arm: CoreArm,
    pub resolved_cpus: Vec<u32>,
    pub status: CellStatus,
    pub unavailable_reason: Option<String>,
    pub pairs: Vec<PairRecord>,
    pub claimed: Option<CellClaim>,
    pub decoder_quality: Option<DecoderQualityRecord>,
    pub checkpoint_sha256: Option<String>,
}

/// The [`RECEIPT_FILE`] document of one campaign, with the runner's computed statistics.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkReceipt {
    /// Versioned ordered session observations, also present in the execution journal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_hosts: Vec<HostObservation>,
    /// Versioned frozen reservation chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_ledger: Option<ArtifactPin>,
    pub schema: String,
    pub campaign_id: String,
    /// Canonical family identity; version 3 and later bind resolution evidence to it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub family_id: String,
    pub issue: String,
    /// Repository-relative publication path, used to reject self-references.
    #[serde(default)]
    pub receipt_path: String,
    pub label: ReceiptLabel,
    pub campaign_seed: u64,
    pub settings: SharedSettings,
    /// True when the runner ran with a timing override; such cells are never
    /// confirmatory.
    pub settings_deviation: bool,
    pub protocol: ArtifactPin,
    pub contract: ArtifactPin,
    pub addendum: ArtifactPin,
    pub source: SourceIdentity,
    pub toolchain: String,
    pub host: HostObservation,
    pub lock: LockRecord,
    pub workers: WorkerReport,
    pub execution_log: LogRecord,
    pub checkpoints: CheckpointRecord,
    pub arms: BTreeMap<String, ArmRecord>,
    pub cells: Vec<CellRecord>,
}

impl BenchmarkReceipt {
    /// Decodes a receipt.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|error| format!("receipt does not decode: {error}"))
    }
}

impl CampaignFacts {
    /// Whether two opening records describe the same measurement behavior and
    /// inputs. Git locators are informational at both levels.
    pub fn resume_equivalent(&self, other: &Self) -> bool {
        match (&self.host, &other.host) {
            (Some(a), Some(b)) if a.material_equivalent(b) => {}
            (None, None) => {}
            _ => return false,
        }
        self.trial_ledger == other.trial_ledger
            && self.plan_sha256 == other.plan_sha256
            && self.identity.resume_equivalent(&other.identity)
            && self.protocol == other.protocol
            && self.contract == other.contract
            && self.addendum == other.addendum
            && self.source.producing == other.source.producing
            && self.toolchain == other.toolchain
            && self.settings == other.settings
            && self.settings_deviation == other.settings_deviation
            && self.arms == other.arms
    }
}

/// Details of a `cell-abandoned` journal record.
///
/// From protocol version 4 a resumed session journals one before it measures
/// a cell whose latest attempt neither completed nor was abandoned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CellAbandonment {
    /// Sequence of the abandoned attempt's `cell-start` record.
    pub attempt_start: u64,
}

/// Unfinished cell attempts in the current run's journal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellAttempts {
    unfinished: BTreeMap<String, u64>,
}

impl CellAttempts {
    /// Replays starts, completions and abandonments in O(records × log cells) time.
    pub fn from_journal(records: &[JournalRecord]) -> Self {
        let mut result = Self::default();
        for record in records {
            let key = record_key(record);
            match record.event {
                JournalEvent::CellStart => {
                    result.unfinished.insert(key, record.sequence);
                }
                JournalEvent::CellComplete => {
                    result.unfinished.remove(&key);
                }
                JournalEvent::CellAbandoned => {
                    if let Ok(abandoned) =
                        serde_json::from_value::<CellAbandonment>(record.details.clone())
                    {
                        if result.unfinished.get(&key) == Some(&abandoned.attempt_start) {
                            result.unfinished.remove(&key);
                        }
                    }
                }
                _ => {}
            }
        }
        result
    }

    /// The opening sequence of the latest unfinished attempt of `key`.
    pub fn unfinished(&self, key: &str) -> Option<u64> {
        self.unfinished.get(key).copied()
    }
}

/// Checks fresh decoder quality against the aggregate or frame-level evidence
/// required by the campaign's protocol version.
pub fn validate_decoder_quality(
    arm: &ArmQuality,
    decoder: &DecoderCell,
    protocol_version: u32,
) -> Result<(), String> {
    if protocol_version >= FROZEN_PROTOCOL_VERSION {
        return validate_frame_quality(arm, decoder);
    }
    if arm.interval_method != "wilson-95" {
        return Err("version 1 requires aggregate Wilson BER/FER intervals".into());
    }
    let fer = wilson_interval_95(arm.frame_errors, arm.frames).map_err(|error| error.0)?;
    let ber = wilson_interval_95(arm.bit_errors, arm.bits).map_err(|error| error.0)?;
    if !close(arm.fer, arm.frame_errors as f64 / arm.frames as f64) {
        return Err("FER point differs from aggregate counts".into());
    }
    if !quality_intervals_match(arm, fer, ber) {
        return Err("BER/FER intervals differ from aggregate evidence".into());
    }
    Ok(())
}

/// Checks versioned quality denominators, frame counts, points and interval method
/// against the frozen code/input contract. BER counts information bits (`k`).
/// Each frame vector slot corresponds to the same recorded input in both arms.
pub fn validate_frame_quality(arm: &ArmQuality, decoder: &DecoderCell) -> Result<(), String> {
    if arm.frames != decoder.input.frames || arm.frame_bit_errors.len() as u64 != arm.frames {
        return Err("frame count differs from frozen input".into());
    }
    if decoder.code.k.checked_mul(arm.frames) != Some(arm.bits) || arm.bits == 0 {
        return Err("bit denominator differs from frozen information-bit identity".into());
    }
    let errors = arm
        .frame_bit_errors
        .iter()
        .try_fold(0u64, |n, e| n.checked_add(*e));
    if arm.frame_bit_errors.iter().any(|e| *e > decoder.code.k)
        || errors != Some(arm.bit_errors)
        || arm.frame_bit_errors.iter().filter(|e| **e != 0).count() as u64 != arm.frame_errors
    {
        return Err("aggregate error counts differ from frame evidence".into());
    }
    if !close(arm.ber, arm.bit_errors as f64 / arm.bits as f64) {
        return Err("BER point differs from error counts".into());
    }
    if !close(arm.fer, arm.frame_errors as f64 / arm.frames as f64) {
        return Err("FER point differs from frame error counts".into());
    }
    if arm.interval_method != "frame-hoeffding-95+fer-wilson-95" {
        return Err("versioned protocol requires frame-independent BER intervals".into());
    }
    let fer = wilson_interval_95(arm.frame_errors, arm.frames).map_err(|error| error.0)?;
    let ber = crate::abtest::frame_ber_interval(
        &arm.frame_bit_errors,
        decoder.code.k,
        crate::protocol::SHARED_SETTINGS.quality_confidence,
    )
    .map_err(|error| error.0)?;
    if !quality_intervals_match(arm, fer, ber) {
        return Err("BER/FER intervals differ from the frame evidence".into());
    }
    Ok(())
}

fn quality_intervals_match(arm: &ArmQuality, fer: (f64, f64), ber: (f64, f64)) -> bool {
    [fer.0, fer.1, ber.0, ber.1]
        .into_iter()
        .zip(arm.fer_interval.into_iter().chain(arm.ber_interval))
        .all(|(expected, reported)| close(expected, reported))
}

/// Checks that a matched-algorithm arm reports exactly the declared decoder
/// settings, stopping contract and iteration cap included (P-19). A
/// fastest-quality-compatible arm chooses its own settings.
pub fn validate_decoder_settings(
    arm: &ArmQuality,
    decoder: &crate::protocol::DecoderCell,
) -> Result<(), String> {
    let declared = DecoderArmSettings {
        precision: decoder.precision,
        schedule: decoder.schedule,
        normalization: decoder.normalization.clone(),
        iteration_cap: decoder.iteration_cap,
        stopping: decoder.stopping.clone(),
        batch_size: decoder.batching.batch_size,
    };
    if decoder.arm_kind == crate::protocol::DecoderArmKind::MatchedAlgorithm
        && arm.settings != declared
    {
        return Err(format!(
            "matched-algorithm arm reports settings {:?}, declared {declared:?}",
            arm.settings
        ));
    }
    Ok(())
}

/// Checks one fresh timed execution against its cell declaration (P-17): the
/// applied cache state, the observed workers and CPUs, and reported conversion
/// costs. For `protocol_version` at least [`crate::protocol::FROZEN_PROTOCOL_VERSION`] a cold
/// cell must also execute uncalibrated at its frozen `cold_calls`; version 1
/// cold cells calibrate like warm ones.
pub fn validate_timed_execution(
    execution: &ExecutionRecord,
    declared: &crate::protocol::CellDeclaration,
    resolved_cpus: &[u32],
    protocol_version: u32,
) -> Result<(), String> {
    if execution.cache_state_applied != declared.cache_state {
        return Err(format!(
            "applied cache state {:?}, declared {:?}",
            execution.cache_state_applied, declared.cache_state
        ));
    }
    if declared.cache_state == CacheState::Cold
        && protocol_version >= crate::protocol::FROZEN_PROTOCOL_VERSION
    {
        if execution.calibrated != Some(false) {
            return Err("cold execution calibrated its call count".into());
        }
        if declared.cold_calls.is_none()
            || execution
                .windows
                .iter()
                .any(|window| Some(window.calls) != declared.cold_calls)
        {
            return Err(format!(
                "cold execution windows differ from the frozen cold_calls {:?}",
                declared.cold_calls
            ));
        }
    }
    if execution.workers_observed != declared.workers.declared {
        return Err(format!(
            "observed {} workers, declared {}",
            execution.workers_observed, declared.workers.declared
        ));
    }
    if execution.cpus_observed != resolved_cpus {
        return Err(format!(
            "observed CPUs {:?}, resolved {resolved_cpus:?}",
            execution.cpus_observed
        ));
    }
    if declared.conversion_costs_included && execution.conversion.is_none() {
        return Err("execution reports no conversion costs".into());
    }
    Ok(())
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() <= 1e-10 * left.abs().max(right.abs()).max(1.0)
}

fn record_key(record: &JournalRecord) -> String {
    record
        .case
        .as_ref()
        .and_then(|case| case.get("key"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

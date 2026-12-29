use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};

use experiments_common::{
    ExecutionLog, HostFacts, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord, Sha256Digest,
};
use serde::{Deserialize, Serialize};

use crate::grid::{in_both_threads, Grid};
use crate::runner::{CallingThread, Carrier, ColdScope, Routes, RrefMode};
use crate::{cells, find_cell, Budget, Cell, Field, Operation, Result};

mod check;
mod draw;
mod minimum;
#[cfg(test)]
mod tests;
mod verify;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
struct ArmName(String);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
struct Snapshot(String);
impl Snapshot {
    fn parse(label: String) -> Result<Self> {
        if label.is_empty()
            || label == "."
            || label == ".."
            || !label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err("invalid snapshot label".into());
        }
        Ok(Self(label))
    }

    fn directory(&self, root: &Path, grid: Grid) -> PathBuf {
        match grid {
            Grid::Frozen => root.join(&self.0),
            Grid::OffGrid => root.join("offgrid/snapshots").join(&self.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum DenominatorKind {
    Native,
    Fallback,
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArmConfig {
    name: ArmName,
    command: Vec<String>,
    denominator: DenominatorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pairs: Option<Vec<String>>,
    // Applies to both grids; omission selects every budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budgets: Option<Vec<Budget>>,
    // Read by draw, verify and the checks for missing, failed and mismatching arms, which decide
    // whether a unit is complete. Timed runs use the client's eligibility replies and, of these
    // rules, only the one for a defect of the client.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<ArmRule>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "kebab-case", deny_unknown_fields)]
enum ArmRule {
    // ext/ntl_arm.cpp:118, ext/givaro_dense_arm.cpp:10, ext/linbox_toomcook_arm.cpp:186,
    // ext/linbox_sparse_arm.cpp:129, ext/fflas_sparse_arm.cpp:62, ext/flint_sparse_fallback.c:12.
    Operations {
        allowed: Vec<Operation>,
    },
    // ext/ntl_arm.cpp:125, ext/givaro_dense_arm.cpp:152, ext/sparse_givaro.h:131,
    // ext/linbox_toomcook_arm.cpp:117-124.
    MaxCharacteristic {
        max: u64,
    },
    MaxDegree {
        max: usize,
    },
    // ext/givaro_dense_arm.cpp:120-124, ext/sparse_givaro.h:101-106, ext/protocol.h:166-175.
    FieldTables {
        max_order: u64,
        bytes_per_entry: u64,
        max_bytes: u64,
    },
    // ext/linbox_toomcook_arm.cpp:190.
    EvaluationPoints {},
    // ext/linbox_toomcook_arm.cpp:20-30 and :188.
    Binomial {},
    // LinBox's Toom-Cook fold drops the modulus coefficient of degree d-1. The client does not
    // test for it, so timing applies this rule too.
    ZeroSubleadingCoefficient {},
}

impl ArmRule {
    fn exclusion(
        &self,
        p: u64,
        degree: usize,
        operation: Option<Operation>,
    ) -> Option<&'static str> {
        match self {
            Self::Operations { allowed }
                if allowed.is_empty() || operation.is_some_and(|op| !allowed.contains(&op)) =>
            {
                Some("operation is outside the configured reference operation set")
            }
            Self::MaxCharacteristic { max } if p > *max => {
                Some("characteristic exceeds the configured reference bound")
            }
            Self::MaxDegree { max } if degree > *max => {
                Some("degree exceeds the configured reference bound")
            }
            Self::FieldTables {
                max_order,
                bytes_per_entry,
                max_bytes,
            } => {
                let q = u32::try_from(degree)
                    .ok()
                    .and_then(|degree| p.checked_pow(degree));
                q.is_none_or(|q| {
                    q > *max_order
                        || (u128::from(q) + u128::from(p))
                            .checked_mul(u128::from(*bytes_per_entry))
                            .is_none_or(|bytes| bytes > u128::from(*max_bytes))
                })
                .then_some("field order exceeds the configured GFqDom table limits")
            }
            Self::EvaluationPoints {} if degree < 2 || degree as u64 > p.div_ceil(2) => {
                Some("Toom-Cook requires 2d-1 distinct prime-field evaluation points")
            }
            Self::Binomial {} if !(p - 1).is_multiple_of(Self::binomial_congruence(degree)) => {
                Some("no irreducible binomial of this degree over the prime field")
            }
            _ => None,
        }
    }

    /// The reason a client gives wrong products over `modulus` (constant first), if it does.
    fn defect(&self, modulus: &[u64]) -> Option<&'static str> {
        (matches!(self, Self::ZeroSubleadingCoefficient {})
            && modulus.iter().rev().nth(1).is_some_and(|&c| c != 0))
        .then_some("modulus has a nonzero coefficient of degree d-1, which LinBox Toom-Cook drops")
    }

    fn binomial_congruence(degree: usize) -> u64 {
        let mut modulus = if degree.is_multiple_of(4) { 2 } else { 1 };
        let mut remaining = degree as u64;
        let mut divisor = 2;
        while divisor <= remaining / divisor {
            if remaining.is_multiple_of(divisor) {
                modulus *= divisor;
                while remaining.is_multiple_of(divisor) {
                    remaining /= divisor;
                }
            }
            divisor += 1;
        }
        modulus * remaining
    }
}

impl ArmConfig {
    fn exclusion(
        &self,
        p: u64,
        modulus: &[u64],
        operation: Option<Operation>,
    ) -> Option<&'static str> {
        self.defect(modulus).or_else(|| {
            self.rules
                .iter()
                .find_map(|rule| rule.exclusion(p, modulus.len() - 1, operation))
        })
    }

    fn defect(&self, modulus: &[u64]) -> Option<&'static str> {
        self.rules.iter().find_map(|rule| rule.defect(modulus))
    }

    /// Forward sparse clients compete at each shape regardless of historical `pairs`.
    fn selects(&self, cell: Cell, budget: Budget) -> bool {
        let spec = cell.field.spec();
        let pair = format!("{}/{}", cell.operation.name(), spec.name);
        self.budgets.as_ref().is_none_or(|b| b.contains(&budget))
            && (Grid::for_field(cell.field) == Grid::OffGrid
                || self.pairs.as_ref().is_none_or(|p| p.contains(&pair))
                || (cell.operation.is_forward_sparse()
                    && self.rules.iter().any(|rule| {
                        matches!(rule, ArmRule::Operations { allowed } if allowed.contains(&cell.operation))
                    })
                    && self.exclusion(spec.p, &spec.modulus, Some(cell.operation)).is_none()))
    }

    /// Whether a unit needs this arm's client: it is selected and no rule excludes the cell.
    fn applies(&self, cell: Cell, budget: Budget) -> bool {
        let spec = cell.field.spec();
        self.selects(cell, budget)
            && self
                .exclusion(spec.p, &spec.modulus, Some(cell.operation))
                .is_none()
    }
}

const GF2_CHECK_FAILED: &str = "gf2 failed its check; comparison unavailable";
const DEADLINE_EXCEEDED: &str = "deadline exceeded";

/// The arms that apply to a unit and whose check has an outcome that `selected`
/// accepts. `unit.checks` follows `variants`.
fn applicable_arms<'a>(
    variants: &'a [Variant],
    unit: &Unit,
    selected: impl Fn(&Check) -> bool,
) -> Vec<&'a str> {
    let mut names: Vec<_> = variants
        .iter()
        .zip(&unit.checks)
        .filter(|(variant, check)| variant.needed && selected(&check.outcome))
        .filter_map(|(variant, _)| variant.reference.as_ref())
        .map(|name| name.0.as_str())
        .collect();
    // The worker variants of one arm are adjacent.
    names.dedup();
    names
}

/// The applicable arms whose own check failed, without those that the end of the
/// run's time interrupted.
fn failed_arms<'a>(variants: &'a [Variant], unit: &Unit) -> Vec<&'a str> {
    applicable_arms(variants, unit, |outcome| match outcome {
        Check::Failed { reason } => reason != GF2_CHECK_FAILED && reason != DEADLINE_EXCEEDED,
        _ => false,
    })
}

/// The applicable arms whose output differs from gf2's.
fn mismatching_arms<'a>(variants: &'a [Variant], unit: &Unit) -> Vec<&'a str> {
    applicable_arms(variants, unit, |outcome| {
        matches!(outcome, Check::Mismatch { .. })
    })
}

fn arms_note(label: &str, names: &[&str]) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!(" {label}={}", names.join(","))
    }
}

/// The report suffix of a unit without an eligible reference.
fn eligibility_note(variants: &[Variant], unit: &Unit) -> &'static str {
    let eligible = variants
        .iter()
        .zip(&unit.checks)
        .any(|(variant, check)| variant.reference.is_some() && check.outcome == Check::Eligible);
    if eligible {
        ""
    } else {
        " eligible-references=none"
    }
}

/// The arms that apply to a unit of `units` and lack their client or one of its libraries.
fn missing_arms<'a>(
    arms: &'a [ArmConfig],
    references: &BTreeMap<ArmName, ReferenceIdentity>,
    units: &[(Cell, Budget)],
) -> Vec<&'a str> {
    arms.iter()
        .filter(|arm| references[&arm.name].is_missing())
        .filter(|arm| {
            units
                .iter()
                .any(|&(cell, budget)| arm.applies(cell, budget))
        })
        .map(|arm| arm.name.0.as_str())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BinaryIdentity {
    sha256: Option<Sha256Digest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReferenceIdentity {
    executable: BinaryIdentity,
    libraries: Vec<BinaryIdentity>,
}

impl ReferenceIdentity {
    fn is_missing(&self) -> bool {
        self.executable.sha256.is_none() || self.libraries.iter().any(|lib| lib.sha256.is_none())
    }
}

// This equality is the entire reuse rule; source revisions and run labels are
// descriptive and never invalidate evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    driver_sha256: Sha256Digest,
    gf2_sha256: Sha256Digest,
    fixture_sha256: Sha256Digest,
    references: BTreeMap<ArmName, ReferenceIdentity>,
    configuration_sha256: Sha256Digest,
    master_seed: u64,
    host: HostFacts,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    Indication,
    Window,
    /// The checks of a window without its timing rounds, kept out of its log.
    StartCheck,
}

impl Mode {
    /// The word that begins each report line of a run.
    fn label(self) -> &'static str {
        match self {
            Self::Indication => "indication",
            Self::Window => "window",
            Self::StartCheck => "start-check",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
enum Check {
    Eligible,
    Ineligible {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dominance: Option<Dominance>,
    },
    Failed {
        reason: String,
    },
    Mismatch {
        location: String,
    },
    Deferred {
        pass_count: usize,
    },
    NotReached,
}

impl Check {
    fn ineligible(reason: impl Into<String>) -> Self {
        Self::Ineligible {
            reason: reason.into(),
            dominance: None,
        }
    }

    fn from_validation(result: std::result::Result<(), check::Problem>) -> Self {
        match result {
            Ok(()) => Self::Eligible,
            Err(check::Problem::Mismatch(location)) => Self::Mismatch { location },
            Err(check::Problem::Invalid(reason)) => Self::Failed { reason },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Dominance {
    fastest_check: Duration,
    bound: Duration,
    output_verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CheckedArm {
    arm: ArmName,
    outcome: Check,
    #[serde(skip_serializing_if = "Option::is_none")]
    workers: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routes: Option<Routes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check_elapsed: Option<Duration>,
    /// Absent for an arm that made no call and from the records of drivers that
    /// did not state it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    calling_thread: Option<CallingThread>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sample {
    round: usize,
    position: usize,
    arm: ArmName,
    calls: u64,
    total_ns: u64,
    ns_per_call: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timing_kind: Option<TimingKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cold_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cold_scope: Option<ColdScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workers: Option<usize>,
    /// Absent from the records of drivers that did not state it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    calling_thread: Option<CallingThread>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TimingKind {
    IncludingFirstCall,
    SteadyState,
    FirstUse,
    SparseProductOnly,
    SparseFromCsr,
}

impl TimingKind {
    fn label(self) -> &'static str {
        match self {
            Self::IncludingFirstCall => "including-first-call",
            Self::SteadyState => "steady-state",
            Self::FirstUse => "first-use",
            Self::SparseProductOnly => "first-use-product-only",
            Self::SparseFromCsr => "first-use-from-csr",
        }
    }
}

const LEGACY_SPARSE: &str = "gf2 first call excluded, reference first call included";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TimingSummary {
    medians_ns: BTreeMap<ArmName, f64>,
    denominator_arm: Option<ArmName>,
    denominator_kind: DenominatorKind,
    ratio: Option<f64>,
}

impl Default for TimingSummary {
    fn default() -> Self {
        Self {
            medians_ns: BTreeMap::new(),
            denominator_arm: None,
            denominator_kind: DenominatorKind::None,
            ratio: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Unit {
    cell: Cell,
    budget: Budget,
    identity: Identity,
    checks: Vec<CheckedArm>,
    samples: Vec<Sample>,
    medians_ns: BTreeMap<ArmName, f64>,
    denominator_arm: Option<ArmName>,
    denominator_kind: DenominatorKind,
    ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_use: Option<TimingSummary>,
    failure: Option<String>,
    complete: bool,
    /// Off-grid tie margin, the check spread behind it and every pruned reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pruning: Option<Pruning>,
}

/// How an off-grid unit chose the references it timed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pruning {
    /// Relative tie margin: the largest spread among `repeated`, or the floor if larger.
    tie_margin: f64,
    /// Whether the measured spread or the lower guard set the margin.
    margin_source: MarginSource,
    /// The lower guard on the margin.
    margin_floor: f64,
    /// Median check of the fastest reference, the tie reference.
    fastest_check: Duration,
    /// `fastest_check × (1 + tie_margin)`; references at or below it are timed.
    tie_limit: Duration,
    /// Every reference whose check was repeated, in configuration order.
    repeated: Vec<RepeatedChecks>,
    pruned: Vec<PrunedArm>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum MarginSource {
    /// The largest measured spread of repeated checks.
    Spread,
    /// Measured spreads all lie below the lower guard.
    Floor,
    /// No reference kept two checks; the whole selection window is tied.
    Unmeasured,
}

/// The checks of one reference: the ranking check first, then the repeats.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RepeatedChecks {
    arm: ArmName,
    checks: Vec<Duration>,
    median: Duration,
}

/// A verified reference left out of timing, with the median check that ranked it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PrunedArm {
    arm: ArmName,
    check_elapsed: Duration,
}

impl Unit {
    fn first_use_kind(&self, arm: &ArmName) -> Option<TimingKind> {
        let mut scopes = self
            .samples
            .iter()
            .filter(|sample| &sample.arm == arm)
            .map(|sample| sample.cold_scope);
        let scope = scopes.next().flatten();
        scopes.all(|other| other == scope).then_some(match scope {
            None => TimingKind::SparseProductOnly,
            Some(ColdScope::CompressedRows) => TimingKind::SparseFromCsr,
        })
    }

    fn timing(&self) -> &'static str {
        if self.first_use.is_some() {
            TimingKind::SteadyState.label()
        } else if self.cell.operation.is_forward_sparse() {
            LEGACY_SPARSE
        } else {
            TimingKind::IncludingFirstCall.label()
        }
    }

    fn first_use_arms(&self) -> Vec<&str> {
        let mut arms = BTreeMap::new();
        for sample in &self.samples {
            *arms.entry(sample.arm.0.as_str()).or_insert(true) &= sample.calls == 1;
        }
        arms.into_iter()
            .filter_map(|(arm, single)| single.then_some(arm))
            .collect()
    }

    fn ratio_for(&self, arm: &ArmName) -> Option<f64> {
        self.ratio_between(arm, self.denominator_arm.as_ref()?)
    }

    fn ratio_between(&self, arm: &ArmName, denominator: &ArmName) -> Option<f64> {
        if self.timing() == LEGACY_SPARSE {
            return None;
        }
        ratio_between(&self.medians_ns, arm, denominator)
    }
}

fn ratio_between(
    medians: &BTreeMap<ArmName, f64>,
    arm: &ArmName,
    denominator: &ArmName,
) -> Option<f64> {
    Some(medians.get(arm)? / medians.get(denominator)?)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum Event {
    Run {
        snapshot: Snapshot,
        mode: Mode,
        budgets: Vec<Budget>,
        deadline_s: u64,
        run: Box<RunRecord>,
        identity: Identity,
        configuration: serde_json::Value,
        /// SHA-256 of the `--units` file; absent when the run selects the whole grid.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        units_sha256: Option<Sha256Digest>,
        /// Distinct feature lists of the gf2-core units in the timed arm's build.
        /// Absent from the records of drivers that did not check them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gf2_core_features: Option<Vec<Vec<String>>>,
    },
    Check {
        cell: Cell,
        budget: Budget,
        check: CheckedArm,
    },
    Sample {
        cell: Cell,
        budget: Budget,
        sample: Sample,
    },
    Unit {
        unit: Box<Unit>,
    },
    Reuse {
        cell: Cell,
        budget: Budget,
        identity: Identity,
    },
}

#[derive(Clone, Debug)]
struct Variant {
    name: ArmName,
    reference: Option<ArmName>,
    command: Vec<String>,
    workers: Option<usize>,
    denominator: DenominatorKind,
    unavailable: Option<String>,
    /// Whether this is a reference that applies to the unit, by [`ArmConfig::applies`].
    needed: bool,
}

impl Variant {
    /// The thread that makes the timed calls of this invocation: gf2 calls from a
    /// worker of the pool that `--workers` builds and otherwise from the main
    /// thread, and the reference protocol prescribes the main thread.
    fn calling_thread(&self) -> CallingThread {
        if self.reference.is_none() && self.workers.is_some() {
            CallingThread::PoolWorker
        } else {
            CallingThread::Main
        }
    }
}

#[derive(Clone, Debug)]
struct CpuSet(Vec<usize>);
impl CpuSet {
    fn parse(text: &str) -> Result<Self> {
        let mut cpus = BTreeSet::new();
        for part in text.split(',') {
            let (first, last) = match part.split_once('-') {
                Some((a, b)) => (a.parse::<usize>()?, b.parse::<usize>()?),
                None => {
                    let n = part.parse()?;
                    (n, n)
                }
            };
            if first > last {
                return Err("reversed CPU range".into());
            }
            cpus.extend(first..=last);
        }
        if cpus.is_empty() {
            return Err("empty CPU set".into());
        }
        Ok(Self(cpus.into_iter().collect()))
    }
    fn from_status(status: &str) -> Result<Self> {
        Self::parse(
            status
                .lines()
                .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
                .ok_or("missing Cpus_allowed_list in /proc/self/status")?
                .trim(),
        )
    }
    fn current() -> Result<Self> {
        Self::from_status(&fs::read_to_string("/proc/self/status")?)
    }
    fn affinity(&self, budget: Budget) -> String {
        let cpus = match budget {
            Budget::OneCore => &self.0[..1],
            Budget::CoreSet => &self.0,
        };
        cpus.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn rotation(count: usize, round: usize) -> Vec<usize> {
    (0..count)
        .map(|position| (position + round) % count)
        .collect()
}
fn median(samples: &[f64]) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}
fn median_duration(samples: &[Duration]) -> Duration {
    let mut sorted = samples.to_vec();
    sorted.sort();
    sorted[sorted.len() / 2]
}
fn completed_rounds(unit: &Unit) -> usize {
    let eligible = unit
        .checks
        .iter()
        .filter(|check| matches!(check.outcome, Check::Eligible))
        .count();
    unit.samples.len().checked_div(eligible).unwrap_or_default()
}

fn configuration(
    arms: &[ArmConfig],
    cpus: &CpuSet,
    grid: Grid,
    held_out_tower: Option<Field>,
) -> serde_json::Value {
    let mut config = serde_json::json!({
        "arms": arms,
        "grid": grid.cells(),
        "fields": grid.fields().iter().map(|field| field.spec()).collect::<Vec<_>>(),
        "cpus": cpus.0,
    });
    if grid == Grid::OffGrid {
        config["offgrid_sha256"] = serde_json::json!(Sha256Digest::of(crate::grid::OFF_GRID_BYTES));
    }
    let both_threads: Vec<_> = grid
        .cells()
        .into_iter()
        .filter(|&cell| held_out_tower.is_none() && in_both_threads(cell, Budget::CoreSet))
        .map(Cell::id)
        .collect();
    if !both_threads.is_empty() {
        config["both_threads"] = serde_json::json!(both_threads);
    }
    if let Some(tower) = held_out_tower {
        config["held_out_tower"] = serde_json::json!(tower);
    }
    config
}

fn executable(text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    if path.components().count() > 1 || path.is_absolute() {
        return path;
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(&path))
        .find(|p| p.is_file())
        .unwrap_or(path)
}
fn binary(path: PathBuf) -> Result<BinaryIdentity> {
    let sha256 = match Sha256Digest::of_file(&path) {
        Ok(digest) => Some(digest),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    Ok(BinaryIdentity { sha256 })
}
fn loaded_libraries(executable: &Path) -> Result<Vec<BinaryIdentity>> {
    let output = match Command::new("ldd").arg(executable).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    let text = format!("{stdout}\n{stderr}");
    if text.contains("not a dynamic executable") || text.contains("statically linked") {
        return Ok(Vec::new());
    }
    if !output.status.success() {
        return Err(format!("ldd failed for {}: {}", executable.display(), text.trim()).into());
    }
    library_paths(&text)
        .into_iter()
        .map(|path| path.map_or(Ok(BinaryIdentity { sha256: None }), binary))
        .collect()
}
/// The libraries an `ldd` listing names, `None` for each one the loader does not find.
fn library_paths(listing: &str) -> Vec<Option<PathBuf>> {
    let mut paths: Vec<_> = listing
        .lines()
        .filter_map(|line| {
            let resolved = line
                .split_once("=>")
                .map_or(line, |(_, resolved)| resolved)
                .trim();
            if line.contains("=>") && resolved.starts_with("not found") {
                return Some(None);
            }
            let path = resolved.split_whitespace().next()?;
            path.starts_with('/').then(|| Some(PathBuf::from(path)))
        })
        .collect();
    paths.sort();
    paths
}
fn expand(text: &str) -> Result<String> {
    let result = if text.contains("${GF2_EXT_ROOT}") {
        text.replace("${GF2_EXT_ROOT}", &std::env::var("GF2_EXT_ROOT")?)
    } else {
        text.to_owned()
    };
    if result.contains('$') {
        return Err("only ${GF2_EXT_ROOT} expansion is supported".into());
    }
    Ok(result)
}
fn arm_configs(bytes: &[u8]) -> Result<Vec<ArmConfig>> {
    let mut arms: Vec<ArmConfig> = serde_json::from_slice(bytes)?;
    let known_pairs: BTreeSet<_> = cells()
        .into_iter()
        .map(|cell| {
            let parts = cell.id();
            let (field, operation_and_cell) = parts.split_once('/').expect("cell id has a field");
            let (operation, _) = operation_and_cell
                .split_once('/')
                .expect("cell id has an operation");
            format!("{operation}/{field}")
        })
        .collect();
    let mut names = BTreeSet::new();
    for arm in &mut arms {
        if arm.name.0.is_empty()
            || arm.name.0 == RrefMode::TRANSFORM_ARM
            || Carrier::ALL.iter().any(|&carrier| {
                arm.name.0 == carrier.arm_name() || arm.name == pool_worker_arm(carrier)
            })
            || !arm
                .name
                .0
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            || !names.insert(arm.name.clone())
            || arm.command.is_empty()
            || arm.denominator == DenominatorKind::None
            || arm.budgets.as_ref().is_some_and(Vec::is_empty)
        {
            return Err("invalid or duplicate arm configuration".into());
        }
        if let Some(pairs) = &arm.pairs {
            for pair in pairs {
                if !known_pairs.contains(pair) {
                    return Err(format!("unknown pair {pair:?} in arm {}", arm.name.0).into());
                }
            }
        }
        arm.command = arm
            .command
            .iter()
            .map(|arg| expand(arg))
            .collect::<Result<_>>()?;
        arm.command[0] = executable(&arm.command[0]).to_string_lossy().into_owned();
    }
    Ok(arms)
}

fn selected_carriers(cell: Cell, held_out_tower: Option<Field>) -> &'static [Carrier] {
    match held_out_tower {
        None => Carrier::for_cell(cell),
        Some(tower) if cell.field == tower => &[Carrier::Tower],
        Some(_) => &[Carrier::Quotient],
    }
}

/// The arm that times `carrier` from a pool worker beside its main-thread arm.
fn pool_worker_arm(carrier: Carrier) -> ArmName {
    ArmName(format!("{}-pool-worker", carrier.arm_name()))
}

/// The carriers timed from both threads on a unit; the run-time ratio is informational.
fn pool_worker_carriers(cell: Cell, budget: Budget, carriers: &[Carrier]) -> Vec<Carrier> {
    carriers
        .iter()
        .copied()
        .filter(|&carrier| carrier != Carrier::Runtime && in_both_threads(cell, budget))
        .collect()
}

fn variants(
    gf2: &Path,
    arms: &[ArmConfig],
    identity: &Identity,
    budget: Budget,
    cpus: &CpuSet,
    cell: Cell,
    carriers: &[Carrier],
) -> Vec<Variant> {
    let frozen = Grid::for_field(cell.field) == Grid::Frozen;
    let modulus = cell.field.spec().modulus;
    let mut result: Vec<_> = carriers
        .iter()
        .map(|&carrier| {
            let mut command = vec![gf2.to_string_lossy().into_owned()];
            if let Some(option) = carrier.option() {
                command.extend(["--carrier".into(), option.into()]);
            }
            Variant {
                name: ArmName(carrier.arm_name().into()),
                reference: None,
                command,
                workers: (budget == Budget::OneCore).then_some(1),
                denominator: DenominatorKind::None,
                unavailable: carrier.gap(cell).map(str::to_owned),
                needed: false,
            }
        })
        .collect();
    for carrier in pool_worker_carriers(cell, budget, carriers) {
        let main = result
            .iter()
            .find(|variant| variant.name.0 == carrier.arm_name())
            .expect("every carrier has a main-thread arm");
        result.push(Variant {
            name: pool_worker_arm(carrier),
            workers: Some(cpus.0.len()),
            ..main.clone()
        });
    }
    if frozen && cell.operation == Operation::Rref {
        let mut transform = result[0].clone();
        transform.name = ArmName(RrefMode::TRANSFORM_ARM.into());
        transform.command.push(RrefMode::TRANSFORM_FLAG.into());
        result.push(transform);
    }
    for arm in arms {
        let workers = match budget {
            Budget::OneCore => vec![1],
            Budget::CoreSet => vec![1, cpus.0.len()],
        };
        for (index, worker) in workers.into_iter().enumerate() {
            let id = &identity.references[&arm.name];
            let unavailable = if !arm.selects(cell, budget) {
                Some("not-selected".into())
            } else if let Some(reason) = arm.defect(&modulus) {
                Some(reason.into())
            } else if id.executable.sha256.is_none() {
                Some("absent".into())
            } else if id.libraries.iter().any(|lib| lib.sha256.is_none()) {
                Some("absent library".into())
            } else if frozen
                && arm.denominator == DenominatorKind::Fallback
                && cell.operation != Operation::SparseRref
            {
                Some("fallback is only eligible for sparse rref".into())
            } else {
                None
            };
            result.push(Variant {
                name: ArmName(format!("{}/workers-{worker}/variant-{index}", arm.name.0)),
                reference: Some(arm.name.clone()),
                command: arm.command.clone(),
                workers: Some(worker),
                denominator: arm.denominator,
                unavailable,
                needed: arm.applies(cell, budget),
            });
        }
    }
    result
}

#[derive(Clone, Copy)]
enum ChildDeadline {
    Wall(Instant),
    OffGridCheck(Instant),
    /// A stub run without a timeout; the stub's exit status reports a deadline.
    #[cfg(test)]
    FromStub,
    /// An off-grid check of a stub run without a timeout, its exit status preserved.
    #[cfg(test)]
    OffGridFromStub,
}

/// Preserves command failures as exit codes, even when the arm dies by signal.
const PRESERVE_EXIT_STATUS: [&str; 4] = ["sh", "-c", "\"$@\"; exit $?", "check"];

impl ChildDeadline {
    fn unit_deadline_reached(self, now: Instant) -> bool {
        matches!(self, Self::Wall(end) if now >= end)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CheckTimeout {
    BeforeLaunch,
    Running,
}

impl std::fmt::Display for CheckTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(DEADLINE_EXCEEDED)
    }
}

impl std::error::Error for CheckTimeout {}

/// Runs `command` pinned to `cpus` in its own process group and collects its output.
///
/// At an expired deadline the whole group is killed, so a descendant that keeps the
/// output pipes open ends with the command. A descendant that leaves the group
/// (`setsid`, `setpgid`) or that the kernel refuses to signal is caller error: it
/// is outside this bound, and a refused signal is returned once the output closes.
fn bounded(command: &[String], cpus: &str, deadline: ChildDeadline) -> Result<Output> {
    let off_grid_check = match deadline {
        ChildDeadline::OffGridCheck(_) => true,
        #[cfg(test)]
        ChildDeadline::OffGridFromStub => true,
        _ => false,
    };
    let end = match deadline {
        ChildDeadline::Wall(end) | ChildDeadline::OffGridCheck(end) => Some(end),
        #[cfg(test)]
        _ => None,
    };
    if end.is_some_and(|end| Instant::now() >= end) {
        return Err(if off_grid_check {
            CheckTimeout::BeforeLaunch.into()
        } else {
            DEADLINE_EXCEEDED.into()
        });
    }
    let mut child = if off_grid_check {
        let mut child = Command::new(PRESERVE_EXIT_STATUS[0]);
        child.args(&PRESERVE_EXIT_STATUS[1..]).arg("taskset");
        child
    } else {
        Command::new("taskset")
    };
    let mut child = child
        .args(["-c", cpus])
        .args(command)
        .env_remove("RAYON_NUM_THREADS")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    // The watchdog stays armed until the leader has exited, so a command that closes
    // its output pipes early still meets its deadline. The leader is reaped only after
    // the watchdog is disarmed: until then its zombie keeps the group id from reuse.
    let group = Pid::from_child(&child);
    let (stop, stopped) = mpsc::channel::<()>();
    let (fired, status, stdout, stderr) = thread::scope(|scope| {
        let watchdog = scope.spawn(move || -> std::io::Result<bool> {
            let Some(end) = end else {
                return Ok(false);
            };
            let remaining = end.saturating_duration_since(Instant::now());
            if stopped.recv_timeout(remaining) != Err(RecvTimeoutError::Timeout) {
                return Ok(false);
            }
            // ESRCH: every member has already exited.
            match kill_process_group(group, Signal::KILL) {
                Ok(()) | Err(Errno::SRCH) => Ok(true),
                Err(error) => Err(error.into()),
            }
        });
        let errors = scope.spawn(move || read_all(stderr.as_mut()));
        let output = read_all(stdout.as_mut());
        let errors = errors.join();
        let exited = loop {
            match waitid(
                WaitId::Pid(group),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            ) {
                Err(Errno::INTR) => {}
                exited => break exited,
            }
        };
        drop(stop);
        let watchdog = watchdog.join();
        let status = exited
            .map_err(std::io::Error::from)
            .and_then(|_| child.wait());
        (watchdog, status, output, errors)
    });
    let fired = fired.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
    let output = Output {
        status: status?,
        stdout: stdout?,
        stderr: stderr.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
    };
    match deadline {
        ChildDeadline::OffGridCheck(end) if fired || Instant::now() >= end => {
            Err(CheckTimeout::Running.into())
        }
        ChildDeadline::Wall(end) if fired || Instant::now() >= end => Err(DEADLINE_EXCEEDED.into()),
        #[cfg(test)]
        ChildDeadline::FromStub if matches!(output.status.code(), Some(124 | 137)) => {
            Err(DEADLINE_EXCEEDED.into())
        }
        _ => Ok(output),
    }
}

fn read_all(pipe: Option<&mut impl Read>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    Ineligible {
        cell: String,
        ineligible: String,
    },
    Timing {
        cell: String,
        calls: u64,
        total_ns: u64,
        ns_per_call: f64,
        cold_ns: Option<u64>,
        cold_scope: Option<ColdScope>,
        workers: Option<usize>,
        calling_thread: Option<CallingThread>,
        routes: Option<Routes>,
    },
}
#[derive(Clone)]
struct Measurement {
    calls: u64,
    total_ns: u64,
    ns_per_call: f64,
    cold_ns: Option<u64>,
    cold_scope: Option<ColdScope>,
    workers: Option<usize>,
    calling_thread: CallingThread,
    routes: Option<Routes>,
}
fn invoke(
    variant: &Variant,
    cell: Cell,
    fixture: &Path,
    out: &Path,
    minimum: u64,
    cpus: &str,
    deadline: ChildDeadline,
) -> Result<std::result::Result<Measurement, String>> {
    let reply = invoke_by_id(variant, &cell.id(), fixture, out, minimum, cpus, deadline)?;
    if let Ok(time) = &reply {
        if cell.operation.is_forward_sparse()
            && (time.cold_ns.is_none_or(|ns| ns == 0)
                || (minimum == 0 && (time.calls != 1 || time.cold_ns != Some(time.total_ns))))
        {
            return Err("invalid or missing first-use timing in forward sparse arm reply".into());
        }
    }
    Ok(reply)
}

fn invoke_by_id(
    variant: &Variant,
    cell: &str,
    fixture: &Path,
    out: &Path,
    minimum: u64,
    cpus: &str,
    deadline: ChildDeadline,
) -> Result<std::result::Result<Measurement, String>> {
    if out.exists() {
        fs::remove_dir_all(out)?;
    }
    let mut command = variant.command.clone();
    command.extend([
        "--cell".into(),
        cell.into(),
        "--fixture".into(),
        fixture.to_string_lossy().into_owned(),
        "--out".into(),
        out.to_string_lossy().into_owned(),
        "--min-sample-ms".into(),
        minimum.to_string(),
    ]);
    if let Some(workers) = variant.workers {
        command.extend(["--workers".into(), workers.to_string()]);
    }
    let output = bounded(&command, cpus, deadline)?;
    if !output.status.success() {
        return Err(format!(
            "exit {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    match serde_json::from_slice::<Reply>(&output.stdout)? {
        Reply::Ineligible {
            cell: id,
            ineligible,
        } if id == cell => Ok(Err(ineligible)),
        Reply::Timing {
            cell: id,
            calls,
            total_ns,
            ns_per_call,
            cold_ns,
            cold_scope,
            workers,
            calling_thread,
            routes,
        } if id == cell
            && calls > 0
            && ns_per_call.is_finite()
            && ns_per_call > 0.
            && u128::from(total_ns) >= u128::from(minimum) * 1_000_000 =>
        {
            let mean = total_ns as f64 / calls as f64;
            if (mean - ns_per_call).abs() > mean * 1e-9 {
                return Err("inconsistent timing".into());
            }
            // A client that does not report its thread follows the invocation.
            let expected = variant.calling_thread();
            if calling_thread.is_some_and(|reported| reported != expected) {
                return Err(format!(
                    "{} timed its calls from another thread than {expected:?}",
                    variant.name.0
                )
                .into());
            }
            Ok(Ok(Measurement {
                calls,
                total_ns,
                ns_per_call,
                cold_ns,
                cold_scope,
                workers,
                calling_thread: expected,
                routes,
            }))
        }
        _ => Err("invalid cell or timing in arm reply".into()),
    }
}

struct ReferencePruning {
    check_floor: Duration,
    dominance_factor: u32,
    provisional_factor: u32,
    provisional_growth: u32,
    max_arms: usize,
    selection_factor: u32,
    tie_floor: f64,
    tie_repeats: usize,
}

/// D-12 of @/issue/47c1538f, applied to each off-grid unit at its single shape.
const D12: ReferencePruning = ReferencePruning {
    check_floor: Duration::from_secs(3),
    dominance_factor: 5,
    provisional_factor: 5,
    provisional_growth: 2,
    max_arms: 3,
    selection_factor: 2,
    // Lower guard on the tie margin, which is the largest relative range of the
    // repeated checks of the references inside the selection window.
    tie_floor: 0.01,
    // Extra calls of each windowed reference's check: three checks per reference.
    tie_repeats: 2,
};

enum ReferenceLimit {
    Provisional { bound: Duration, pass_count: usize },
    Dominance { bound: Duration, fastest: Duration },
}

impl ReferenceLimit {
    fn deadline(self, deadline: ChildDeadline, start: Instant) -> (ChildDeadline, Option<Self>) {
        let ChildDeadline::Wall(end) = deadline else {
            return (deadline, None);
        };
        let bound = match self {
            Self::Provisional { bound, .. } | Self::Dominance { bound, .. } => bound,
        };
        if bound < end.saturating_duration_since(start) {
            (ChildDeadline::OffGridCheck(start + bound), Some(self))
        } else {
            (ChildDeadline::OffGridCheck(end), None)
        }
    }

    fn timeout_outcome(self) -> Check {
        match self {
            Self::Provisional { pass_count, .. } => Check::Deferred { pass_count },
            Self::Dominance { bound, fastest } => Check::Ineligible {
                reason: "dominated".into(),
                dominance: Some(Dominance {
                    fastest_check: fastest,
                    bound,
                    output_verified: false,
                }),
            },
        }
    }
}

impl ReferencePruning {
    fn provisional_bound(&self, carrier_check: Duration) -> Duration {
        self.check_floor
            .max(carrier_check.saturating_mul(self.provisional_factor))
    }

    fn dominance_limit(&self, fastest: Duration) -> ReferenceLimit {
        ReferenceLimit::Dominance {
            bound: self
                .check_floor
                .max(fastest.saturating_mul(self.dominance_factor)),
            fastest,
        }
    }

    /// Keeps every reference whose median check ties with the fastest, then the
    /// fastest few within `selection_factor`; marks the rest `pruned`.
    ///
    /// `repeated` holds the checks of each reference inside the selection window
    /// (indexed like `checks`), the ranking check first. The margin is their
    /// largest relative range, never below `tie_floor`. When no eligible reference
    /// kept two checks (repeats cut short, or every windowed reference failed them)
    /// the margin is `Unmeasured` and spans the selection window.
    fn select(
        &self,
        checks: &mut [CheckedArm],
        completed: &BTreeSet<(Duration, usize)>,
        repeated: &BTreeMap<usize, Vec<Duration>>,
    ) -> Option<Pruning> {
        if repeated.is_empty() {
            return None;
        }
        let median_of = |index: usize, elapsed: Duration| {
            repeated
                .get(&index)
                .map_or(elapsed, |samples| median_duration(samples))
        };
        let ranked: BTreeSet<(Duration, usize)> = completed
            .iter()
            .filter(|&&(_, index)| checks[index].outcome == Check::Eligible)
            .map(|&(elapsed, index)| (median_of(index, elapsed), index))
            .collect();
        let &(fastest, _) = ranked.first()?;
        let measurable = || {
            repeated.iter().filter(|&(&index, samples)| {
                checks[index].outcome == Check::Eligible && samples.len() > 1
            })
        };
        let measured = measurable().next().is_some();
        let spread = measurable()
            .filter_map(|(_, samples)| {
                let (min, max) = (samples.iter().min()?, samples.iter().max()?);
                Some((*max - *min).as_secs_f64() / min.as_secs_f64().max(f64::MIN_POSITIVE))
            })
            .fold(0., f64::max);
        let (tie_margin, margin_source) = if !measured {
            // No noise estimate: the selection window itself ties, nothing inside it is pruned.
            (
                f64::from(self.selection_factor) - 1.,
                MarginSource::Unmeasured,
            )
        } else if spread >= self.tie_floor {
            (spread, MarginSource::Spread)
        } else {
            (self.tie_floor, MarginSource::Floor)
        };
        let tie_limit = fastest.mul_f64(1. + tie_margin);
        let limit = fastest.saturating_mul(self.selection_factor);
        let mut pruned = Vec::new();
        for (rank, &(elapsed, index)) in ranked.iter().enumerate() {
            if elapsed > tie_limit && (rank >= self.max_arms || elapsed > limit) {
                checks[index].outcome = Check::ineligible("pruned");
                pruned.push(PrunedArm {
                    arm: checks[index].arm.clone(),
                    check_elapsed: elapsed,
                });
            }
        }
        Some(Pruning {
            tie_margin,
            margin_source,
            margin_floor: self.tie_floor,
            fastest_check: fastest,
            tie_limit,
            repeated: repeated
                .iter()
                .map(|(&index, samples)| RepeatedChecks {
                    arm: checks[index].arm.clone(),
                    checks: samples.clone(),
                    median: median_duration(samples),
                })
                .collect(),
            pruned,
        })
    }
}

struct Engine<'a> {
    previous_checks: &'a [CheckedArm],
    log: &'a mut ExecutionLog,
    identity: &'a Identity,
    variants: Vec<Variant>,
    affinity: String,
    mode: Mode,
    deadline: ChildDeadline,
    minimum_ms: u64,
}
impl Engine<'_> {
    fn measure(
        &mut self,
        cell: Cell,
        budget: Budget,
        fixture: &Path,
        workspace: &Path,
    ) -> Result<Unit> {
        self.measure_with(cell, budget, fixture, workspace, Instant::now, invoke)
    }

    /// Repeats the check of reference `index` up to `tie_repeats` times, pushing
    /// each passing check's elapsed time. Stops at the unit deadline or a check
    /// timeout, which leave the reference as it is, and returns the outcome of a
    /// check that fails or does not validate, as a first check would record it.
    #[allow(clippy::too_many_arguments)]
    fn repeat_check(
        &self,
        index: usize,
        fastest: Duration,
        cell: Cell,
        fixture: &Path,
        workspace: &Path,
        now: &impl Fn() -> Instant,
        invoke: &mut impl FnMut(
            &Variant,
            Cell,
            &Path,
            &Path,
            u64,
            &str,
            ChildDeadline,
        ) -> Result<std::result::Result<Measurement, String>>,
        samples: &mut Vec<Duration>,
    ) -> Option<Check> {
        let variant = &self.variants[index];
        let out = workspace.join(format!("arm-{index}"));
        let gf2_out = workspace.join("arm-0");
        for _ in 0..D12.tie_repeats {
            if self.deadline.unit_deadline_reached(now()) {
                return None;
            }
            let start = now();
            let (deadline, _) = D12.dominance_limit(fastest).deadline(self.deadline, start);
            let outcome = match invoke(variant, cell, fixture, &out, 0, &self.affinity, deadline) {
                Ok(Err(reason)) => Check::ineligible(reason),
                Err(error) if error.is::<CheckTimeout>() => return None,
                Err(error) => Check::Failed {
                    reason: error.to_string(),
                },
                Ok(Ok(_)) => match self.validate(cell, fixture, &out, Some(&gf2_out), deadline) {
                    Ok(check) => check,
                    Err(error) if error.is::<CheckTimeout>() => return None,
                    Err(error) => Check::Failed {
                        reason: error.to_string(),
                    },
                },
            };
            if outcome != Check::Eligible {
                return Some(outcome);
            }
            samples.push(now().duration_since(start));
        }
        None
    }

    fn measure_with(
        &mut self,
        cell: Cell,
        budget: Budget,
        fixture: &Path,
        workspace: &Path,
        now: impl Fn() -> Instant,
        mut invoke: impl FnMut(
            &Variant,
            Cell,
            &Path,
            &Path,
            u64,
            &str,
            ChildDeadline,
        ) -> Result<std::result::Result<Measurement, String>>,
    ) -> Result<Unit> {
        let mut unit = Unit {
            cell,
            budget,
            identity: self.identity.clone(),
            checks: vec![],
            samples: vec![],
            medians_ns: BTreeMap::new(),
            denominator_arm: None,
            denominator_kind: DenominatorKind::None,
            ratio: None,
            first_use: cell
                .operation
                .is_forward_sparse()
                .then(TimingSummary::default),
            failure: None,
            complete: false,
            pruning: None,
        };
        let grid = Grid::for_field(cell.field);
        // Check wall time includes setup and validation, neither of which ranks forward products.
        let rank_checks = grid == Grid::OffGrid && !cell.operation.is_forward_sparse();
        let mut completed_references = BTreeSet::new();
        let mut mismatches: Vec<(ArmName, PathBuf)> = Vec::new();
        let gf2_out = workspace.join("arm-0");
        let mut pending = VecDeque::from_iter(0..self.variants.len());
        let mut deferred = VecDeque::new();
        let mut provisional_bound = Duration::MAX;
        let mut pass_count = 1;
        let mut growth = 1_u32;
        loop {
            let Some(index) = pending.pop_front() else {
                if deferred.is_empty() || self.deadline.unit_deadline_reached(now()) {
                    break;
                }
                std::mem::swap(&mut pending, &mut deferred);
                if completed_references.is_empty() {
                    // A lone survivor cannot delay a faster candidate.
                    if pending.len() == 1 {
                        provisional_bound = Duration::MAX;
                    }
                    growth = growth.saturating_mul(D12.provisional_growth);
                    pass_count += 1;
                }
                continue;
            };
            let retrying = index < unit.checks.len();
            if retrying && self.deadline.unit_deadline_reached(now()) {
                break;
            }
            let variant = &self.variants[index];
            let out = workspace.join(format!("arm-{index}"));
            let mut workers = None;
            let mut calling_thread = None;
            let mut routes = None;
            let mut check_elapsed = None;
            let off_grid_reference = grid == Grid::OffGrid && variant.reference.is_some();
            let outcome = if variant.unavailable.as_deref() == Some("not-selected") {
                Check::ineligible("not-selected")
            } else if grid == Grid::OffGrid
                && variant.unavailable.is_none()
                && self.deadline.unit_deadline_reached(now())
            {
                Check::NotReached
            } else if unit.failure.is_some() {
                Check::Failed {
                    reason: GF2_CHECK_FAILED.into(),
                }
            } else if let Some(reason) = &variant.unavailable {
                Check::ineligible(reason.clone())
            } else {
                let start = now();
                let (deadline, limit) = if off_grid_reference && rank_checks {
                    let limit = completed_references.first().map_or_else(
                        || {
                            // The identical variant can recur under both CPU budgets.
                            let prior = self
                                .previous_checks
                                .iter()
                                .find(|c| c.arm == variant.name && c.outcome == Check::Eligible)
                                .and_then(|c| c.check_elapsed)
                                .unwrap_or_default();
                            ReferenceLimit::Provisional {
                                bound: provisional_bound
                                    .max(D12.provisional_bound(prior))
                                    .saturating_mul(growth),
                                pass_count,
                            }
                        },
                        |&(elapsed, _)| D12.dominance_limit(elapsed),
                    );
                    limit.deadline(self.deadline, start)
                } else if let (Grid::OffGrid, ChildDeadline::Wall(end)) = (grid, self.deadline) {
                    (ChildDeadline::OffGridCheck(end), None)
                } else {
                    (self.deadline, None)
                };
                let result = match invoke(variant, cell, fixture, &out, 0, &self.affinity, deadline)
                {
                    Ok(Err(reason)) => Ok(Check::ineligible(reason)),
                    Err(error)
                        if limit.is_none()
                            && error.downcast_ref() == Some(&CheckTimeout::BeforeLaunch) =>
                    {
                        Ok(Check::NotReached)
                    }
                    Err(error) => Err(error),
                    Ok(Ok(time)) => {
                        workers = time.workers;
                        calling_thread = Some(time.calling_thread);
                        if variant.reference.is_none() {
                            routes = time.routes;
                        }
                        self.validate(
                            cell,
                            fixture,
                            &out,
                            (index != 0).then_some(gf2_out.as_path()),
                            deadline,
                        )
                    }
                };
                let outcome = match result {
                    Ok(outcome) => outcome,
                    Err(error) => match limit {
                        Some(limit) if error.is::<CheckTimeout>() => limit.timeout_outcome(),
                        _ => Check::Failed {
                            reason: error.to_string(),
                        },
                    },
                };
                let elapsed = now().duration_since(start);
                if off_grid_reference && outcome != Check::NotReached {
                    check_elapsed = Some(elapsed);
                    if outcome == Check::Eligible {
                        completed_references.insert((elapsed, index));
                    }
                } else if grid == Grid::OffGrid
                    && [Carrier::Quotient, Carrier::Tower]
                        .iter()
                        .any(|carrier| variant.name.0 == carrier.arm_name())
                    && outcome == Check::Eligible
                {
                    provisional_bound = provisional_bound.min(D12.provisional_bound(elapsed));
                }
                if let (Check::Mismatch { .. }, Some(reference)) = (&outcome, &variant.reference) {
                    if self
                        .validate(cell, fixture, &out, None, deadline)
                        .is_ok_and(|check| check == Check::Eligible)
                    {
                        mismatches.push((reference.clone(), out));
                    }
                }
                outcome
            };
            if variant.reference.is_none()
                && variant.unavailable.is_none()
                && outcome != Check::Eligible
            {
                unit.failure
                    .get_or_insert_with(|| format!("{} failed its check", variant.name.0));
            }
            let checked = CheckedArm {
                arm: variant.name.clone(),
                outcome,
                workers,
                routes,
                check_elapsed,
                calling_thread,
            };
            let is_deferred = matches!(checked.outcome, Check::Deferred { .. });
            if is_deferred {
                deferred.push_back(index);
            }
            if grid == Grid::Frozen || is_deferred {
                self.log.append(&Event::Check {
                    cell,
                    budget,
                    check: checked.clone(),
                })?;
            }
            if !retrying {
                unit.checks.push(checked);
            } else if checked.outcome != Check::NotReached {
                unit.checks[index] = checked;
            }
        }
        if grid == Grid::OffGrid {
            if completed_references.is_empty() && self.deadline.unit_deadline_reached(now()) {
                unit.failure.get_or_insert_with(|| {
                    "deadline exceeded before any reference check completed".into()
                });
            }
            let mut repeated = BTreeMap::new();
            if let Some(&(fastest, _)) = completed_references.first().filter(|_| rank_checks) {
                let window = fastest.saturating_mul(D12.selection_factor);
                let windowed: Vec<_> = completed_references
                    .iter()
                    .filter(|&&(elapsed, _)| elapsed <= window)
                    .copied()
                    .collect();
                // One passing reference has no tie to decide, and a start check times none.
                if completed_references.len() > 1 && !matches!(self.mode, Mode::StartCheck) {
                    for (elapsed, index) in windowed {
                        let mut samples = vec![elapsed];
                        let failure = self.repeat_check(
                            index,
                            fastest,
                            cell,
                            fixture,
                            workspace,
                            &now,
                            &mut invoke,
                            &mut samples,
                        );
                        if let Some(outcome) = failure {
                            // A reference that fails a repeat is never timed.
                            unit.checks[index].outcome = outcome;
                        }
                        repeated.insert(index, samples);
                    }
                }
            }
            if rank_checks {
                unit.pruning = D12.select(&mut unit.checks, &completed_references, &repeated);
            }
            for check in unit
                .checks
                .iter()
                .filter(|check| !matches!(check.outcome, Check::Deferred { .. }))
            {
                self.log.append(&Event::Check {
                    cell,
                    budget,
                    check: check.clone(),
                })?;
            }
        }
        let eligible: Vec<_> = unit
            .checks
            .iter()
            .enumerate()
            .filter_map(|(index, check)| (check.outcome == Check::Eligible).then_some(index))
            .collect();
        let eligible_references = || {
            eligible
                .iter()
                .copied()
                .filter(|&i| self.variants[i].reference.is_some())
        };
        if unit.failure.is_none() && eligible_references().next().is_none() {
            for (i, (name, out)) in mismatches.iter().enumerate() {
                if mismatches[..i].iter().any(|(other, path)| {
                    name != other
                        && self
                            .validate(cell, fixture, out, Some(path), self.deadline)
                            .is_ok_and(|check| check == Check::Eligible)
                }) {
                    let mut names: Vec<_> = mismatches.iter().map(|(name, _)| &*name.0).collect();
                    names.dedup();
                    unit.failure = Some(format!(
                        "gf2 disagrees with agreeing references: {}",
                        names.join(", ")
                    ));
                }
            }
        }
        // A unit that the deadline ends stays unfinished, and a later window checks every arm again.
        if unit.failure.is_none()
            && !matches!(self.mode, Mode::Indication)
            && !self.deadline.unit_deadline_reached(now())
        {
            let mut problems = Vec::new();
            for (problem, names) in [
                (
                    "reference arms failed their check",
                    failed_arms(&self.variants, &unit),
                ),
                (
                    "reference arms mismatch gf2",
                    mismatching_arms(&self.variants, &unit),
                ),
            ] {
                if !names.is_empty() {
                    problems.push(format!("{problem}: {}", names.join(", ")));
                }
            }
            let mismatched = unit
                .checks
                .iter()
                .any(|check| matches!(check.outcome, Check::Mismatch { .. }));
            if mismatched && eligible_references().next().is_none() {
                problems.push("no reference matches gf2".into());
            }
            if !problems.is_empty() {
                unit.failure = Some(problems.join("; "));
            }
        }
        if matches!(self.mode, Mode::StartCheck) {
            return Ok(unit);
        }
        let round_count = 5;
        if unit.failure.is_none() {
            'timing: for round in 0..round_count {
                for (position, slot) in rotation(eligible.len(), round).into_iter().enumerate() {
                    let variant = &self.variants[eligible[slot]];
                    let result = invoke(
                        variant,
                        cell,
                        fixture,
                        &workspace.join("timing"),
                        self.minimum_ms,
                        &self.affinity,
                        self.deadline,
                    );
                    let time = match result {
                        Ok(Ok(time)) => time,
                        Err(error)
                            if matches!(self.mode, Mode::Indication)
                                && error.to_string() == DEADLINE_EXCEEDED =>
                        {
                            let completed = completed_rounds(&unit);
                            if completed == 0 {
                                unit.failure = Some(error.to_string());
                            }
                            break 'timing;
                        }
                        other => {
                            unit.failure = Some(match other {
                                Ok(Err(reason)) => reason,
                                Err(error) => error.to_string(),
                                _ => unreachable!(),
                            });
                            break 'timing;
                        }
                    };
                    if cell.operation.is_forward_sparse()
                        && unit
                            .samples
                            .iter()
                            .find(|s| s.arm == variant.name)
                            .is_some_and(|s| s.cold_scope != time.cold_scope)
                    {
                        unit.failure = Some(format!(
                            "{} changed its first-use timing scope",
                            variant.name.0
                        ));
                        break 'timing;
                    }
                    let sample = Sample {
                        round,
                        position,
                        arm: variant.name.clone(),
                        calls: time.calls,
                        total_ns: time.total_ns,
                        ns_per_call: time.ns_per_call,
                        timing_kind: Some(
                            if cell.operation.is_forward_sparse() && self.minimum_ms > 0 {
                                TimingKind::SteadyState
                            } else if time.calls == 1 {
                                TimingKind::FirstUse
                            } else {
                                TimingKind::IncludingFirstCall
                            },
                        ),
                        cold_ns: time.cold_ns,
                        cold_scope: time.cold_scope,
                        workers: time.workers,
                        calling_thread: Some(time.calling_thread),
                    };
                    self.log.append(&Event::Sample {
                        cell,
                        budget,
                        sample: sample.clone(),
                    })?;
                    unit.samples.push(sample);
                }
            }
        }
        let completed = completed_rounds(&unit);
        if unit.failure.is_none() && completed > 0 {
            let summarize = |value: fn(&Sample) -> f64, first_use: bool| {
                let mut summary = TimingSummary::default();
                for &index in &eligible {
                    let arm = &self.variants[index];
                    let samples: Vec<_> = unit
                        .samples
                        .iter()
                        .filter(|s| s.arm == arm.name && s.round < completed)
                        .map(value)
                        .collect();
                    summary
                        .medians_ns
                        .insert(arm.name.clone(), median(&samples));
                }
                let scope = |index: usize| unit.first_use_kind(&self.variants[index].name);
                if let Some(index) = eligible_references().min_by(|&a, &b| {
                    // Prefer the current definition where references report both scopes.
                    (if first_use {
                        scope(b).cmp(&scope(a))
                    } else {
                        std::cmp::Ordering::Equal
                    })
                    .then_with(|| {
                        summary.medians_ns[&self.variants[a].name]
                            .total_cmp(&summary.medians_ns[&self.variants[b].name])
                    })
                }) {
                    let denominator = &self.variants[index];
                    summary.denominator_arm = Some(denominator.name.clone());
                    summary.denominator_kind = denominator.denominator;
                    if !first_use || scope(0) == scope(index) {
                        summary.ratio = ratio_between(
                            &summary.medians_ns,
                            &self.variants[0].name,
                            &denominator.name,
                        );
                    }
                }
                summary
            };
            let steady_or_inclusive = summarize(
                |s| s.ns_per_call,
                cell.operation.is_forward_sparse() && self.minimum_ms == 0,
            );
            if unit.first_use.is_some() {
                unit.first_use = Some(summarize(
                    |s| s.cold_ns.expect("checked forward sparse timing") as f64,
                    true,
                ));
            }
            unit.medians_ns = steady_or_inclusive.medians_ns;
            unit.denominator_arm = steady_or_inclusive.denominator_arm;
            unit.denominator_kind = steady_or_inclusive.denominator_kind;
            unit.ratio = steady_or_inclusive.ratio;
            unit.complete = completed == round_count;
        }
        self.log.append(&Event::Unit {
            unit: Box::new(unit.clone()),
        })?;
        Ok(unit)
    }
}

/// Largest ratio to the fastest reference that passes.
const GATE: f64 = 0.95;

/// The report suffix that states, on a unit timed from both threads, whether both
/// readings of `carrier` pass; empty on every other unit.
fn both_readings(
    unit: &Unit,
    carrier: Carrier,
    ratio_for: impl Fn(&ArmName) -> Option<f64>,
) -> &'static str {
    if !in_both_threads(unit.cell, unit.budget) || carrier == Carrier::Runtime {
        return "";
    }
    let main = ratio_for(&ArmName(carrier.arm_name().into()));
    match (main, ratio_for(&pool_worker_arm(carrier))) {
        (Some(main), Some(pooled)) if main <= GATE && pooled <= GATE => " both_readings=pass",
        (Some(_), Some(_)) => " both_readings=fail",
        _ => " both_readings=missing",
    }
}

/// The report suffix that names the thread of an arm's recorded calls.
fn recorded_thread(unit: &Unit, arm: &ArmName) -> &'static str {
    let check = unit.checks.iter().find(|check| check.arm == *arm);
    match check.and_then(|check| check.calling_thread) {
        Some(CallingThread::Main) => " calling_thread=main",
        Some(CallingThread::PoolWorker) => " calling_thread=pool-worker",
        None => " calling_thread=unrecorded",
    }
}

fn reuse_unit(
    log: &mut ExecutionLog,
    events: &[Event],
    cell: Cell,
    budget: Budget,
    identity: &Identity,
) -> Result<Option<Unit>> {
    let Some(unit) = reusable(events, cell, budget, identity) else {
        return Ok(None);
    };
    log.append(&Event::Reuse {
        cell,
        budget,
        identity: identity.clone(),
    })?;
    Ok(Some(unit.clone()))
}

fn reusable<'a>(
    events: &'a [Event],
    cell: Cell,
    budget: Budget,
    identity: &Identity,
) -> Option<&'a Unit> {
    events.iter().rev().find_map(|event| match event {
        Event::Unit { unit }
            if unit.complete
                && unit.cell == cell
                && unit.budget == budget
                && unit.identity == *identity =>
        {
            Some(unit.as_ref())
        }
        _ => None,
    })
}

fn check_worker(args: &[String], out: &mut dyn Write) -> Result<()> {
    let [id, fixture, out_dir, rest @ ..] = args else {
        return Err("invalid check arguments".into());
    };
    let cell = find_cell(id).ok_or("unknown check cell")?;
    let expected = match rest {
        [] => None,
        [path] => Some(Path::new(path)),
        _ => return Err("invalid check arguments".into()),
    };
    let result = Check::from_validation(check::validate(
        cell,
        Path::new(fixture),
        Path::new(out_dir),
        expected,
    ));
    serde_json::to_writer(out, &result)?;
    Ok(())
}

impl Engine<'_> {
    fn validate(
        &self,
        cell: Cell,
        fixture: &Path,
        out: &Path,
        expected: Option<&Path>,
        deadline: ChildDeadline,
    ) -> Result<Check> {
        #[cfg(test)]
        {
            let _ = deadline;
            Ok(Check::from_validation(check::validate(
                cell, fixture, out, expected,
            )))
        }
        #[cfg(not(test))]
        {
            let mut command = vec![
                std::env::current_exe()?.to_string_lossy().into_owned(),
                "__check".into(),
                cell.id(),
                fixture.to_string_lossy().into_owned(),
                out.to_string_lossy().into_owned(),
            ];
            if let Some(expected) = expected {
                command.push(expected.to_string_lossy().into_owned());
            }
            let output = bounded(&command, &self.affinity, deadline)?;
            if !output.status.success() {
                return Err(format!(
                    "validation exit {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
            match serde_json::from_slice(&output.stdout)? {
                Check::Ineligible { reason, .. } => Ok(Check::Failed { reason }),
                Check::Deferred { .. } | Check::NotReached => {
                    Err("unexpected validation status".into())
                }
                outcome => Ok(outcome),
            }
        }
    }
}

/// What `experiments/common/timed_build.py` records beside an executable whose
/// build it accepted.
#[derive(Deserialize)]
struct AcceptedBuild {
    sha256: Sha256Digest,
    gf2_core_features: Vec<Vec<String>>,
    /// Absent from a record whose build did not check the kernel crate.
    gf2_kernels_simd_features: Option<Vec<Vec<String>>>,
}

/// Returns the gf2-core features of the timed arm's build. Refuses an arm of
/// digest `sha256` without a matching record, one whose record lacks the kernel
/// features and one that carries `test-support` of gf2-core, whose observation
/// stores the timed calls would run, or of gf2-kernels-simd.
fn timed_features(arm: &Path, sha256: &Sha256Digest) -> Result<Vec<Vec<String>>> {
    let mut path = arm.as_os_str().to_owned();
    path.push(".build.json");
    let refused = |reason: String| {
        format!(
            "refusing to time {}: {reason}; rebuild with run.sh build",
            arm.display()
        )
    };
    let bytes = fs::read(&path).map_err(|error| refused(format!("no build record: {error}")))?;
    let build: AcceptedBuild = serde_json::from_slice(&bytes)?;
    if build.sha256 != *sha256 {
        return Err(refused("it changed after its checked build".into()).into());
    }
    let Some(kernels) = &build.gf2_kernels_simd_features else {
        return Err(refused("its record states no gf2-kernels-simd features".into()).into());
    };
    for (name, units) in [
        ("gf2-core", &build.gf2_core_features),
        ("gf2-kernels-simd", kernels),
    ] {
        if units
            .iter()
            .flatten()
            .any(|feature| feature == "test-support")
        {
            return Err(refused(format!("{name} was built with test-support")).into());
        }
    }
    Ok(build.gf2_core_features)
}

struct Request {
    mode: Mode,
    grid: Grid,
    held_out_tower: Option<Field>,
    snapshot: Snapshot,
    selected: Vec<Cell>,
    budgets: Vec<Budget>,
    /// The `--units` selection in run order; without it, each selected cell in every budget.
    units: Option<Vec<(Cell, Budget)>>,
    units_sha256: Option<Sha256Digest>,
    deadline_s: u64,
}

/// Reads a `--units` file: one `CELL BUDGET` per line, blank lines ignored, kept in
/// file order. Refuses an empty file, a cell outside `grid`, an unknown budget and a
/// repeated unit.
fn read_units(path: &Path, grid: Grid) -> Result<(Vec<(Cell, Budget)>, Sha256Digest)> {
    let bytes = fs::read(path)?;
    let cells = grid.cells();
    let mut units = Vec::new();
    for (number, line) in std::str::from_utf8(&bytes)?.lines().enumerate() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let unit = match fields[..] {
            [] => continue,
            [id, budget] => {
                let cell = find_cell(id)
                    .filter(|cell| cells.contains(cell))
                    .ok_or_else(|| format!("units line {}: unknown cell {id}", number + 1))?;
                let budget = match budget {
                    "one-core" => Budget::OneCore,
                    "core-set" => Budget::CoreSet,
                    _ => {
                        return Err(
                            format!("units line {}: unknown budget {budget}", number + 1).into(),
                        )
                    }
                };
                (cell, budget)
            }
            _ => return Err(format!("units line {}: expected CELL BUDGET", number + 1).into()),
        };
        if units.contains(&unit) {
            return Err(format!("units line {}: duplicate unit", number + 1).into());
        }
        units.push(unit);
    }
    if units.is_empty() {
        return Err("units file selects no unit".into());
    }
    Ok((units, Sha256Digest::of(&bytes)))
}

/// Refuses a run whose `--units` file differs from an earlier run of the same snapshot.
fn check_units(events: &[Event], units_sha256: Option<&Sha256Digest>) -> Result<()> {
    for event in events {
        if let Event::Run {
            units_sha256: previous,
            ..
        } = event
        {
            if previous.as_ref() != units_sha256 {
                return Err(
                    "the units selection differs from an earlier run of this snapshot".into(),
                );
            }
        }
    }
    Ok(())
}

fn every_budget(cells: &[Cell], budgets: &[Budget]) -> Vec<(Cell, Budget)> {
    cells
        .iter()
        .flat_map(|&cell| budgets.iter().map(move |&budget| (cell, budget)))
        .collect()
}

impl Request {
    fn parse(args: &[String]) -> Result<Self> {
        if let [command, options @ ..] = args {
            if command == "start-check" {
                let window = ["window", "start-check"].map(String::from);
                return Ok(Self {
                    mode: Mode::StartCheck,
                    ..Self::parse(&[&window[..], options].concat())?
                });
            }
        }
        let [command, label, tail @ ..] = args else {
            return Err("usage: gfpn-compare draw --seed SEED [--list] | minimum LOG... | indicate CELL [--budget one-core|core-set] [--deadline-s N] | window SNAPSHOT [--grid frozen|offgrid [--units FILE] | --held-out TOWER_FIELD] [--deadline-s N] | start-check [the options of window]".into());
        };
        match command.as_str() {
            "indicate" => {
                let cell = find_cell(label).ok_or("unknown cell")?;
                let grid = Grid::for_field(cell.field);
                let (mut budget, mut deadline_s) = (Budget::OneCore, 60);
                for pair in tail.chunks(2) {
                    match pair {
                        [flag, value] if flag == "--budget" => {
                            budget = match value.as_str() {
                                "one-core" => Budget::OneCore,
                                "core-set" => Budget::CoreSet,
                                _ => return Err("unknown budget".into()),
                            }
                        }
                        [flag, seconds] if flag == "--deadline-s" => {
                            deadline_s = seconds.parse()?
                        }
                        _ => {
                            return Err(
                                "expected --budget one-core|core-set or --deadline-s N".into()
                            )
                        }
                    }
                }
                Ok(Self {
                    mode: Mode::Indication,
                    grid,
                    held_out_tower: None,
                    snapshot: Snapshot::parse("indication".into())?,
                    selected: vec![cell],
                    budgets: vec![budget],
                    units: None,
                    units_sha256: None,
                    deadline_s,
                })
            }
            "window" => {
                let (mut grid, mut deadline_s) = (None, None);
                let (mut held_out_tower, mut units_path) = (None, None);
                for pair in tail.chunks(2) {
                    match pair {
                        [flag, value] if flag == "--grid" && grid.is_none() => {
                            grid = Some(Grid::parse(value)?);
                        }
                        [flag, name] if flag == "--held-out" && grid.is_none() => {
                            grid = Some(Grid::OffGrid);
                            let tower = Field::OFF_GRID
                                .iter()
                                .copied()
                                .find(|f| f.has_tower() && f.spec().name == *name)
                                .ok_or_else(|| format!("no configured tower carrier for {name}"))?;
                            held_out_tower = Some(tower);
                        }
                        [flag, value] if flag == "--deadline-s" && deadline_s.is_none() => {
                            deadline_s = Some(value.parse()?);
                        }
                        [flag, path] if flag == "--units" && units_path.is_none() => {
                            units_path = Some(PathBuf::from(path));
                        }
                        _ => return Err("expected --grid frozen|offgrid, --held-out TOWER_FIELD, --units FILE or --deadline-s N".into()),
                    }
                }
                let grid = grid.unwrap_or_default();
                let budgets = if held_out_tower.is_some() {
                    vec![Budget::OneCore]
                } else {
                    Budget::ALL.to_vec()
                };
                let (units, units_sha256) = match units_path {
                    None => (None, None),
                    Some(_) if held_out_tower.is_some() => {
                        return Err("--units selects from --grid, not the held-out set".into())
                    }
                    Some(path) => {
                        let (units, digest) = read_units(&path, grid)?;
                        (Some(units), Some(digest))
                    }
                };
                Ok(Self {
                    mode: Mode::Window,
                    grid,
                    held_out_tower,
                    snapshot: if label == "indication" {
                        return Err("snapshot label indication is reserved for indications".into());
                    } else {
                        Snapshot::parse(label.clone())?
                    },
                    selected: grid.cells(),
                    budgets,
                    units,
                    units_sha256,
                    deadline_s: deadline_s.unwrap_or(8 * 60 * 60),
                })
            }
            _ => Err("expected indicate, window or start-check".into()),
        }
    }
}

/// A unit as a `--units` file lists it.
fn unit_name(cell: Cell, budget: Budget) -> String {
    let budget = match budget {
        Budget::OneCore => "one-core",
        Budget::CoreSet => "core-set",
    };
    format!("{} {budget}", cell.id())
}

fn failed_units(names: &[String]) -> String {
    format!("{} units failed: {}", names.len(), names.join(", "))
}

/// The error of a run that its deadline ended, with the units that failed before it.
fn unfinished(failed: &[String], resumable: &str) -> String {
    let mut text = format!("deadline exceeded; units remain{resumable}");
    if !failed.is_empty() {
        text = format!("{text}; {}", failed_units(failed));
    }
    text
}

/// The paired driver's check of the outputs in `out` against gf2's in
/// `expected`: equal payload bytes, or for PLE an equal rank and a
/// factorization that reconstructs the fixture's matrix.
///
/// # Errors
/// Returns the first difference or an unreadable or invalid output.
pub fn check_output(cell: Cell, fixture: &Path, out: &Path, expected: &Path) -> Result<()> {
    check::validate(cell, fixture, out, Some(expected)).map_err(|problem| match problem {
        check::Problem::Mismatch(reason) | check::Problem::Invalid(reason) => reason.into(),
    })
}

/// Runs the paired comparison CLI with deadline-bounded child processes and
/// writes its report lines to `out`.
/// `verify --order N [--arm NAME] [--grid frozen|offgrid]` checks scaled workloads without samples
/// or log records. `draw --seed SEED [--list]` prints a held-out configuration or
/// each arm's stratum capability and sampled-field eligibility. `draw --grid offgrid --list`
/// lists capability and eligibility on the configured fields. Indications use prebuilt
/// sibling binaries. Window mode measures on the inherited affinity, which the
/// shell entry point sets.
/// `window SNAPSHOT --held-out TOWER_FIELD` runs the off-grid cells on one
/// core, using the tower carrier for that field and the flat carrier elsewhere.
/// `window SNAPSHOT --units FILE` runs the listed `CELL BUDGET` units in file order.
/// `start-check` with the options of a window checks each of its units without timing or
/// log records and names every unit that fails.
///
/// # Errors
/// Returns argument, IO, deadline or failed-unit errors.
pub fn compare_main(out: &mut dyn Write) -> Result<()> {
    let started = Instant::now();
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "__check") {
        return check_worker(&args[1..], out);
    }
    if args.first().is_some_and(|arg| arg == "minimum") {
        return minimum::main(&args[1..], out);
    }
    if args.first().is_some_and(|arg| arg == "verify") {
        return verify::main(&args[1..], out);
    }
    if args.first().is_some_and(|arg| arg == "draw") {
        return draw::main(&args[1..], out);
    }
    let Request {
        mode,
        grid,
        held_out_tower,
        snapshot,
        selected,
        budgets,
        units,
        units_sha256,
        deadline_s,
    } = Request::parse(&args)?;
    let deadline = started
        .checked_add(Duration::from_secs(deadline_s))
        .ok_or("deadline out of range")?;
    let root = RepositoryRoot::containing(&std::env::current_dir()?)?;
    let arms_path = root.resolve(&"experiments/gfpn-compare/arms.json".parse()?);
    let arm_bytes = fs::read(arms_path)?;
    let arms = arm_configs(&arm_bytes)?;
    let cpus = match mode {
        Mode::Indication => match std::env::var("GF2_GFPN_INDICATION_CPUS") {
            Ok(cpus) => CpuSet::parse(&cpus)?,
            Err(std::env::VarError::NotPresent) => {
                let mut cpus = CpuSet::current()?;
                cpus.0.truncate(4);
                cpus
            }
            Err(error) => return Err(error.into()),
        },
        Mode::Window | Mode::StartCheck => CpuSet::current()?,
    };
    let configuration = configuration(&arms, &cpus, grid, held_out_tower);
    let run = RunRecord::observe(
        &root,
        Sha256Digest::of(&serde_json::to_vec(&configuration)?),
        gf2_core::bench_seed::MASTER_SEED,
        RngIdentity {
            algorithm: RngAlgorithm::SplitMix64,
            version: "gf2_core::bench_seed".into(),
        },
    )?;
    let sibling = std::env::current_exe()?
        .parent()
        .ok_or("executable has no parent")?
        .to_path_buf();
    let gf2 = sibling.join("gfpn-gf2-arm");
    let references = arms
        .iter()
        .map(|arm| {
            let executable_path = PathBuf::from(&arm.command[0]);
            let executable = binary(executable_path.clone())?;
            let libraries = if executable.sha256.is_some() {
                loaded_libraries(&executable_path)?
            } else {
                Vec::new()
            };
            Ok((
                arm.name.clone(),
                ReferenceIdentity {
                    executable,
                    libraries,
                },
            ))
        })
        .collect::<Result<_>>()?;
    let identity = Identity {
        driver_sha256: run.identity.executable_sha256.clone(),
        gf2_sha256: Sha256Digest::of_file(&gf2)?,
        fixture_sha256: Sha256Digest::of_file(&sibling.join("gfpn-fixture"))?,
        references,
        configuration_sha256: run.identity.configuration_sha256.clone(),
        master_seed: run.identity.seed,
        host: run.identity.host.clone(),
    };
    let gf2_core_features = timed_features(&gf2, &identity.gf2_sha256)?;
    let units = units.unwrap_or_else(|| every_budget(&selected, &budgets));
    let missing = missing_arms(&arms, &identity.references, &units);
    if !missing.is_empty() {
        let names = missing.join(", ");
        if !matches!(mode, Mode::Indication) {
            return Err(
                format!("window refused: client or library missing for the arms {names}").into(),
            );
        }
        writeln!(out, "indication without the missing arms {names}")?;
    }
    let scratch = matches!(mode, Mode::StartCheck)
        .then(|| verify::Scratch::new("start-check"))
        .transpose()?;
    let campaign = match (&scratch, std::env::var_os("GF2_GFPN_COMPARE_OUT")) {
        (Some(scratch), _) => scratch.0.clone(),
        (None, Some(path)) => PathBuf::from(path),
        (None, None) => {
            let output = Command::new("git")
                .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .output()?;
            if !output.status.success() {
                return Err("cannot resolve git common directory".into());
            }
            PathBuf::from(String::from_utf8(output.stdout)?.trim())
                .parent()
                .ok_or("git common directory has no parent")?
                .join(".agents/campaign-evidence/47c1538f")
        }
    };
    let campaign = snapshot.directory(&campaign, grid);
    let log_path = campaign.join("execution.jsonl");
    let mut log = ExecutionLog::open(&log_path)?;
    let events = ExecutionLog::read::<Event>(&log_path)?;
    check_units(&events, units_sha256.as_ref())?;
    log.append(&Event::Run {
        snapshot,
        mode,
        budgets: budgets.clone(),
        deadline_s,
        run: Box::new(run),
        identity: identity.clone(),
        configuration,
        units_sha256,
        gf2_core_features: Some(gf2_core_features),
    })?;
    let workspace = campaign.join("work");
    fs::create_dir_all(&workspace)?;
    let resumable = if matches!(mode, Mode::StartCheck) {
        ""
    } else {
        "; log is resumable"
    };
    let mut failed: Vec<String> = Vec::new();
    let mut previous = None;
    let mut previous_checks = Vec::new();
    for (cell, budget) in units {
        if previous != Some(cell) {
            previous_checks.clear();
        }
        previous = Some(cell);
        let carriers = selected_carriers(cell, held_out_tower);
        if Instant::now() >= deadline {
            return Err(unfinished(&failed, resumable).into());
        }
        let unit_variants = variants(&gf2, &arms, &identity, budget, &cpus, cell, carriers);
        let reused = if matches!(mode, Mode::Window) {
            reuse_unit(&mut log, &events, cell, budget, &identity)?
        } else {
            None
        };
        let unit = if let Some(unit) = reused {
            unit
        } else {
            let fixture = workspace.join("fixture");
            if fixture.exists() {
                fs::remove_dir_all(&fixture)?;
            }
            let command = vec![
                sibling.join("gfpn-fixture").to_string_lossy().into_owned(),
                "--cell".into(),
                cell.id(),
                "--out".into(),
                fixture.to_string_lossy().into_owned(),
            ];
            let output = bounded(
                &command,
                &cpus.affinity(budget),
                ChildDeadline::Wall(deadline),
            );
            match output {
                Ok(output) if output.status.success() => {}
                other => {
                    let reason = match other {
                        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                        Err(error) => error.to_string(),
                    };
                    let failure = format!("fixture: {reason}");
                    let unit = Unit {
                        cell,
                        budget,
                        identity: identity.clone(),
                        checks: vec![],
                        samples: vec![],
                        medians_ns: BTreeMap::new(),
                        denominator_arm: None,
                        denominator_kind: DenominatorKind::None,
                        ratio: None,
                        first_use: cell
                            .operation
                            .is_forward_sparse()
                            .then(TimingSummary::default),
                        failure: Some(failure.clone()),
                        complete: false,
                        pruning: None,
                    };
                    log.append(&Event::Unit {
                        unit: Box::new(unit),
                    })?;
                    if Instant::now() >= deadline {
                        return Err(unfinished(&failed, resumable).into());
                    }
                    let name = unit_name(cell, budget);
                    let label = mode.label();
                    writeln!(out, "{label} {name} failed: {failure}")?;
                    failed.push(name);
                    continue;
                }
            }
            Engine {
                previous_checks: &previous_checks,
                log: &mut log,
                identity: &identity,
                variants: unit_variants.clone(),
                affinity: cpus.affinity(budget),
                mode,
                deadline: ChildDeadline::Wall(deadline),
                minimum_ms: 100,
            }
            .measure(cell, budget, &fixture, &workspace)?
        };
        if matches!(mode, Mode::StartCheck) {
            if Instant::now() >= deadline {
                return Err(unfinished(&failed, resumable).into());
            }
            let name = unit_name(cell, budget);
            match &unit.failure {
                None => writeln!(out, "{} {name} ok", mode.label())?,
                Some(reason) => {
                    writeln!(out, "{} {name} failed: {reason}", mode.label())?;
                    failed.push(name);
                }
            }
            if grid == Grid::OffGrid {
                previous_checks = unit.checks;
            }
            continue;
        }
        let label = mode.label();
        let failure = unit
            .failure
            .as_ref()
            .map(|f| format!(" failed: {f}"))
            .unwrap_or_default();
        let named_arms = if matches!(mode, Mode::Indication) {
            let missing = missing_arms(&arms, &identity.references, &[(cell, budget)]);
            arms_note("missing-arms", &missing)
                + &arms_note("failed-arms", &failed_arms(&unit_variants, &unit))
                + &arms_note("mismatching-arms", &mismatching_arms(&unit_variants, &unit))
        } else {
            String::new()
        };
        let eligibility = eligibility_note(&unit_variants, &unit).to_owned() + &named_arms;
        let failure = format!("{eligibility}{failure}");
        let timing = unit.timing();
        let timing_note = match timing {
            LEGACY_SPARSE => format!(" timing=\"{timing}\""),
            _ => format!(" timing={timing}"),
        };
        let timing_note = if timing == TimingKind::IncludingFirstCall.label() {
            timing_note + &arms_note("first-use-arms", &unit.first_use_arms())
        } else {
            timing_note
        };
        if grid == Grid::OffGrid {
            let denominator = unit.denominator_arm.as_ref().map_or("none", |arm| &arm.0);
            let second = pool_worker_carriers(cell, budget, carriers);
            let readings = carriers
                .iter()
                .map(|&carrier| (carrier, ArmName(carrier.arm_name().into())))
                .chain(
                    second
                        .into_iter()
                        .map(|carrier| (carrier, pool_worker_arm(carrier))),
                );
            for (carrier, arm) in readings {
                let thread = recorded_thread(&unit, &arm);
                let both = if arm.0 == carrier.arm_name() {
                    both_readings(&unit, carrier, |arm| unit.ratio_for(arm))
                } else {
                    ""
                };
                let ratio = unit
                    .ratio_for(&arm)
                    .map(|ratio| format!("{ratio:.6}"))
                    .unwrap_or_else(|| "none".into());
                let routes = unit
                    .checks
                    .iter()
                    .find(|check| check.arm == arm)
                    .and_then(|check| check.routes.as_ref())
                    .map(serde_json::to_string)
                    .transpose()?
                    .map(|json| format!(" routes={json}"))
                    .unwrap_or_default();
                let carrier_comparison = if carrier == Carrier::Runtime {
                    let const_arm = ArmName(Carrier::Quotient.arm_name().into());
                    let ratio = unit
                        .ratio_between(&arm, &const_arm)
                        .map(|ratio| format!("{ratio:.6}"))
                        .unwrap_or_else(|| "none".into());
                    format!(" runtime_over_const={ratio}")
                } else {
                    String::new()
                };
                let gap = carrier
                    .gap(cell)
                    .map_or(String::new(), |reason| format!(" {reason}"));
                writeln!(
                        out,
                        "{label} {} {} arm={} ratio={ratio} denominator={denominator}{timing_note} rounds={}{}{carrier_comparison}{thread}{both}{gap}{failure}",
                        cell.id(),
                        serde_json::to_string(&budget)?,
                        arm.0,
                        completed_rounds(&unit),
                        routes,
                    )?;
            }
        } else {
            let round_label = if matches!(mode, Mode::Indication) {
                format!(" rounds={}", completed_rounds(&unit))
            } else {
                String::new()
            };
            writeln!(
                out,
                "{label} {} {} ratio={} denominator={:?}{timing_note}{}{}{failure}{round_label}",
                cell.id(),
                serde_json::to_string(&budget)?,
                unit.ratio
                    .filter(|_| timing != LEGACY_SPARSE)
                    .map(|r| format!("{r:.6}"))
                    .unwrap_or_else(|| "none".into()),
                unit.denominator_kind,
                recorded_thread(&unit, &ArmName(Carrier::Quotient.arm_name().into())),
                both_readings(&unit, Carrier::Quotient, |arm| unit.ratio_for(arm)),
            )?;
            for carrier in pool_worker_carriers(cell, budget, carriers) {
                let arm = pool_worker_arm(carrier);
                writeln!(
                    out,
                    "{label} {} {} arm={} ratio={} denominator={:?}{timing_note}{}{eligibility}{round_label}",
                    cell.id(),
                    serde_json::to_string(&budget)?,
                    arm.0,
                    unit.ratio_for(&arm)
                        .map(|r| format!("{r:.6}"))
                        .unwrap_or_else(|| "none".into()),
                    unit.denominator_kind,
                    recorded_thread(&unit, &arm),
                )?;
            }
            let transform_arm = ArmName(RrefMode::TRANSFORM_ARM.into());
            if let Some(transform_ns) = unit.medians_ns.get(&transform_arm) {
                let reduced_ns = unit.medians_ns[&ArmName(Carrier::Quotient.arm_name().into())];
                writeln!(
                        out,
                        "{label} {} {} arm={} median_ns={transform_ns:.6} reduced_over_transform={:.6}{timing_note}{round_label}",
                        cell.id(),
                        serde_json::to_string(&budget)?,
                        transform_arm.0,
                        reduced_ns / transform_ns,
                    )?;
            }
        }
        if let Some(first) = &unit.first_use {
            let ratio_for = |arm: &ArmName| {
                let denominator = first.denominator_arm.as_ref()?;
                (unit.first_use_kind(arm) == unit.first_use_kind(denominator))
                    .then(|| ratio_between(&first.medians_ns, arm, denominator))
                    .flatten()
            };
            let denominator = if grid == Grid::OffGrid {
                first
                    .denominator_arm
                    .as_ref()
                    .map_or("none", |arm| &arm.0)
                    .to_owned()
            } else {
                format!("{:?}", first.denominator_kind)
            };
            let rounds = if grid == Grid::OffGrid || matches!(mode, Mode::Indication) {
                format!(" rounds={}", completed_rounds(&unit))
            } else {
                String::new()
            };
            for variant in unit_variants.iter().take_while(|v| v.reference.is_none()) {
                let arm = &variant.name;
                let arm_note = if grid == Grid::OffGrid || arm.0 != Carrier::Quotient.arm_name() {
                    format!(" arm={}", arm.0)
                } else {
                    String::new()
                };
                let ratio = ratio_for(arm).map_or_else(|| "none".into(), |r| format!("{r:.6}"));
                let timing = if first.medians_ns.contains_key(arm) {
                    unit.first_use_kind(arm)
                        .unwrap_or(TimingKind::FirstUse)
                        .label()
                } else {
                    TimingKind::FirstUse.label()
                };
                let denominator = if first.denominator_arm.as_ref().is_some_and(|reference| {
                    unit.first_use_kind(reference) == unit.first_use_kind(arm)
                }) {
                    denominator.as_str()
                } else {
                    "none"
                };
                let both = carriers
                    .iter()
                    .find(|carrier| arm.0 == carrier.arm_name())
                    .map_or("", |&carrier| both_readings(&unit, carrier, ratio_for));
                let thread = recorded_thread(&unit, arm);
                writeln!(out, "{label} {} {}{arm_note} ratio={ratio} denominator={denominator} timing={timing}{thread}{both}{failure}{rounds}",
                    cell.id(), serde_json::to_string(&budget)?)?;
            }
        }
        if unit.complete && grid == Grid::OffGrid {
            previous_checks = unit.checks;
        }
        if unit.failure.is_some() {
            failed.push(unit_name(cell, budget));
        }
        if Instant::now() >= deadline && !(matches!(mode, Mode::Indication) && unit.ratio.is_some())
        {
            return Err(unfinished(&failed, resumable).into());
        }
    }
    if !failed.is_empty() {
        return Err(format!("{}{resumable}", failed_units(&failed)).into());
    }
    Ok(())
}

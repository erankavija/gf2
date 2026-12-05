//! Neutral, resumable owner-campaign process driver. The launcher builds and
//! stages every executable before preparation. Each handoff names one immutable
//! session; only run-session executes measurement or composition, under the
//! inherited full-host flock. Finalization observes wrapper return and release
//! before publishing terminal evidence. Completed profiles and records export
//! under target/; the run stage retains its authoritative journal.
#![deny(unsafe_code)]
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tuning_campaign_support::campaign::*;
use tuning_campaign_support::host::{
    command_text, inherited_lock, lock_available, require_affinity, CpuAffinity, HostObservation,
};
use tuning_campaign_support::journal::{
    CheckpointStore, ExecutionLog, JournalEvent, ResumeIdentity,
};
use tuning_campaign_support::process::{live_group, ProcessResult};
use tuning_campaign_support::provenance::ProducingInputs;
use tuning_campaign_support::seed::FixtureGenerator;
use tuning_campaign_support::transport;

static SESSION_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static ALL_REAPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
fn check_budget() -> io::Result<()> {
    if SESSION_START
        .get()
        .is_some_and(|start| !may_launch_child(ns(*start)))
    {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "session-budget-exhausted",
        ));
    }
    Ok(())
}
fn run_process(
    command: Command,
    input: &[u8],
    timeout: Duration,
    grace: Duration,
    started: impl FnMut(u32) -> io::Result<()>,
    stderr_callback: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<ProcessResult> {
    tuning_campaign_support::process::run_process(
        command,
        input,
        timeout,
        grace,
        check_budget,
        &ALL_REAPED,
        started,
        stderr_callback,
    )
}
fn invalid(message: impl ToString) -> io::Error {
    io::Error::other(message.to_string())
}
fn encoded<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(invalid)
}
fn read_json<T: serde::de::DeserializeOwned + Serialize>(path: &Path) -> io::Result<T> {
    transport::decode_case(&fs::read_to_string(path)?).map_err(invalid)
}
fn artifact_stage(path: &Path) -> io::Result<&Path> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("artifact has no parent"))?;
    Ok(parent
        .ancestors()
        .find(|ancestor| ancestor.join("execution.log").is_file())
        .unwrap_or(parent))
}
fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<ArtifactIdentity> {
    publish_artifact(artifact_stage(path)?, path, &encoded(value)?)
}
fn artifact(path: &Path) -> io::Result<ArtifactIdentity> {
    Ok(ArtifactIdentity {
        path: fs::canonicalize(path)?,
        sha256: Sha256Digest::of(&fs::read(path)?),
    })
}
fn utc() -> io::Result<String> {
    command_text("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])
}
fn ns(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos())
        .unwrap_or(u64::MAX)
        .max(1)
}

fn record_budget(
    log: &mut ExecutionLog,
    boundary: &str,
    process: &str,
    unit_key: Option<&Sha256Digest>,
) -> io::Result<()> {
    let active_elapsed_ns = SESSION_START.get().map_or(0, |start| ns(*start));
    let may_launch = SESSION_START
        .get()
        .is_none_or(|_| may_launch_child(active_elapsed_ns));
    log.append(
        JournalEvent::DriverDiagnostic,
        None,
        json!({
            "kind":"session-budget-observation",
            "boundary":boundary,
            "process":process,
            "unit_key":unit_key,
            "active_elapsed_ns":active_elapsed_ns,
            "may_launch_child":may_launch,
            "session_budget_seconds":SESSION_BUDGET_SECONDS,
            "child_timeout_seconds":CHILD_TIMEOUT_SECONDS,
            "child_kill_grace_seconds":CHILD_KILL_GRACE_SECONDS,
        }),
    )?;
    if boundary == "before-launch" && !may_launch {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "session-budget-exhausted",
        ));
    }
    Ok(())
}

/// What admits a session to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum HostAdmission {
    /// The single `ccx1-bench-flock.sh --full-host` outer lock.
    FullHostOuterLock,
}
/// The role of the journaled held-lock `HostObservation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum HostObservationRole {
    /// Retained data that gates neither admission nor resume.
    Descriptive,
}
/// Protocol §7 host admission. The driver requires this exact
/// declaration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostAdmissionPolicy {
    admission: HostAdmission,
    host_observation: HostObservationRole,
    /// The serialized `HostObservation` fields, sorted.
    recorded_observations: Vec<String>,
}
impl HostAdmissionPolicy {
    fn declared() -> Self {
        Self {
            admission: HostAdmission::FullHostOuterLock,
            host_observation: HostObservationRole::Descriptive,
            recorded_observations: [
                "affinity",
                "available_memory_kib",
                "cpu_flags",
                "cpu_model",
                "governors",
                "hostname",
                "load_average",
                "observed_utc",
                "os_kernel",
                "smt_active",
                "topology",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        }
    }
}
/// Schema of a committed campaign declaration.
const DECLARATION_SCHEMA: &str = "tuning-campaign-declaration-v1";
/// An owner of one complete-envelope section, serialized as its declaration
/// name. The variant order is the composer's `complete` argument order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Owner {
    Core,
    Algebra,
    Coding,
}
impl Owner {
    const ALL: [Self; 3] = [Self::Core, Self::Algebra, Self::Coding];
    /// The declaration name, which prefixes the owner's stage files and its
    /// producer.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Algebra => "algebra",
            Self::Coding => "coding",
        }
    }
    const fn crate_name(self) -> &'static str {
        match self {
            Self::Core => "gf2-core",
            Self::Algebra => "gf2-algebra",
            Self::Coding => "gf2-coding",
        }
    }
    /// The section the owner's envelope carries.
    const fn section(self) -> &'static str {
        match self {
            Self::Core => "gf2-core/selectors",
            Self::Algebra => "gf2-algebra/permanent",
            Self::Coding => "gf2-coding/encode",
        }
    }
    /// Whether every complete envelope holds the owner's section. The
    /// composer writes a conservative envelope of exactly these owners.
    const fn required(self) -> bool {
        !matches!(self, Self::Coding)
    }
    /// The argument that makes the owner's producer run one fresh child.
    const fn fresh_child(self) -> &'static str {
        match self {
            Self::Core => "--fresh-tuning-process-child",
            Self::Algebra | Self::Coding => "--fresh-child",
        }
    }
    /// Stage file of the owner's envelope, measured or imported.
    fn envelope(self) -> String {
        format!("{}-owner.json", self.as_str())
    }
}

/// A repository-relative file pinned by its SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryArtifact {
    path: String,
    sha256: Sha256Digest,
}
impl RepositoryArtifact {
    /// Reads the file below `root` and requires its declared digest.
    fn read(&self, root: &Path) -> io::Result<Vec<u8>> {
        repository_relative(&self.path)?;
        let bytes = fs::read(root.join(&self.path))?;
        if Sha256Digest::of(&bytes) != self.sha256 {
            return Err(invalid(format!(
                "{} differs from its declared SHA-256",
                self.path
            )));
        }
        Ok(bytes)
    }
}
/// Rejects an absolute, traversing or unnormalized repository path.
fn repository_relative(path: &str) -> io::Result<()> {
    let candidate = Path::new(path);
    if path.is_empty()
        || !candidate
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        || candidate.components().collect::<PathBuf>().as_os_str() != candidate.as_os_str()
    {
        return Err(invalid("declared path must be repository-relative"));
    }
    Ok(())
}
/// An owner the campaign measures, with its declared cell count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MeasuredOwner {
    owner: Token,
    name: Owner,
    cells: u64,
}
/// An owner the campaign takes from a committed envelope without measuring
/// it. The campaign's complete envelope reproduces its `section` wrapper byte
/// for byte.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedOwner {
    owner: Token,
    name: Owner,
    section: String,
    envelope: RepositoryArtifact,
}
/// The committed declaration of one campaign: its issue, which also forms the
/// run-ID prefix `gf2-<issue>-`, protocol, producing-input manifest, measured
/// owners with their cell counts and imported owners. The launcher and driver
/// locate it with [`locate_campaign_declaration`] and identify the
/// recorded declaration by its digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CampaignDeclaration {
    schema: String,
    issue: String,
    protocol: String,
    producing_manifest: String,
    measured_owners: Vec<MeasuredOwner>,
    imported_owners: Vec<ImportedOwner>,
    /// SHA-256 of the located declaration file.
    #[serde(skip)]
    sha256: Option<Sha256Digest>,
}
impl CampaignDeclaration {
    /// The issue named by `gf2-<issue>-...`; eight lowercase hex digits.
    fn issue_of(campaign_id: &str) -> io::Result<&str> {
        campaign_id
            .strip_prefix("gf2-")
            .and_then(|rest| rest.split_once('-'))
            .map(|(issue, _)| issue)
            .filter(|issue| {
                issue.len() == 8
                    && issue
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .ok_or_else(|| invalid("campaign ID lacks a gf2-<issue>- prefix"))
    }
    /// Locates, reads and validates the declaration that `campaign_id` names
    /// below `root`.
    fn for_campaign(root: &Path, campaign_id: &str) -> io::Result<Self> {
        let issue = Self::issue_of(campaign_id)?;
        let bytes = fs::read(root.join(locate_campaign_declaration(root, issue)?))?;
        let mut declaration: Self = serde_json::from_slice(&bytes).map_err(invalid)?;
        declaration.validate(issue)?;
        declaration.sha256 = Some(Sha256Digest::of(&bytes));
        Ok(declaration)
    }
    /// The one `(path, digest)` entry of `identities` whose digest is this
    /// declaration's, which names the declaration as the campaign recorded it.
    fn recorded_in<'a>(
        &self,
        identities: &'a BTreeMap<String, String>,
    ) -> io::Result<(&'a str, &'a str)> {
        let sha256 = self
            .sha256
            .as_ref()
            .ok_or_else(|| invalid("campaign declaration was not located"))?;
        let mut entries = identities
            .iter()
            .filter(|(_, digest)| digest.as_str() == sha256.as_str());
        match (entries.next(), entries.next()) {
            (Some((path, digest)), None) => Ok((path, digest)),
            _ => Err(invalid(
                "behavior identity does not name the campaign declaration exactly once",
            )),
        }
    }
    fn prefix(&self) -> String {
        format!("gf2-{}-", self.issue)
    }
    /// Requires the schema and issue, normalized paths, at least one measured
    /// owner, the measured owners in composition order, no owner twice, and
    /// every required owner measured or imported.
    fn validate(&self, issue: &str) -> io::Result<()> {
        if self.schema != DECLARATION_SCHEMA || self.issue != issue {
            return Err(invalid("campaign declaration schema/issue mismatch"));
        }
        repository_relative(&self.protocol)?;
        repository_relative(&self.producing_manifest)?;
        let measured: Vec<Owner> = self
            .measured_owners
            .iter()
            .map(|owner| owner.name)
            .collect();
        let declared = self.owners();
        if measured.is_empty()
            || !measured.windows(2).all(|pair| pair[0] < pair[1])
            || declared.windows(2).any(|pair| pair[0] == pair[1])
            || Owner::ALL
                .into_iter()
                .any(|owner| owner.required() && !declared.contains(&owner))
            || self.measured_owners.iter().any(|owner| owner.cells == 0)
        {
            return Err(invalid(
                "campaign declaration must measure owners in composition order and cover each required owner once",
            ));
        }
        let crates = self
            .measured_owners
            .iter()
            .map(|owner| (owner.name, &owner.owner))
            .chain(
                self.imported_owners
                    .iter()
                    .map(|owner| (owner.name, &owner.owner)),
            );
        for (name, owner) in crates {
            if owner.as_str() != name.crate_name() {
                return Err(invalid("declared owner crate differs from its name"));
            }
        }
        for imported in &self.imported_owners {
            repository_relative(&imported.envelope.path)?;
            if imported.section != imported.name.section() {
                return Err(invalid("imported owner section mismatch"));
            }
        }
        Ok(())
    }
    fn total_cells(&self) -> u64 {
        self.measured_owners.iter().map(|owner| owner.cells).sum()
    }
    #[cfg(test)]
    fn imported(&self, name: &str) -> Option<&ImportedOwner> {
        self.imported_owners
            .iter()
            .find(|owner| owner.name.as_str() == name)
    }
    /// The declared owners, measured and imported, in composition order.
    fn owners(&self) -> Vec<Owner> {
        let mut owners: Vec<Owner> = self
            .measured_owners
            .iter()
            .map(|owner| owner.name)
            .chain(self.imported_owners.iter().map(|owner| owner.name))
            .collect();
        owners.sort_unstable();
        owners
    }
    fn measures(&self, owner: Owner) -> bool {
        self.measured_owners
            .iter()
            .any(|measured| measured.name == owner)
    }

    /// Staged process identifiers with their fixed arguments: each measured
    /// owner's producer in declaration order, then the composer and driver.
    fn processes(&self) -> Vec<(String, Vec<String>)> {
        self.measured_owners
            .iter()
            .map(|owner| {
                (
                    format!("{}-producer", owner.name.as_str()),
                    vec![owner.name.fresh_child().to_owned()],
                )
            })
            .chain([
                ("composer".to_owned(), vec![]),
                ("driver".to_owned(), vec![]),
            ])
            .collect()
    }
    /// The staged executable names, sorted.
    fn executables(&self) -> Vec<String> {
        let mut names: Vec<String> = self.processes().into_iter().map(|(id, _)| id).collect();
        names.sort();
        names
    }
}
/// Evidence that an imported owner is the declared committed envelope, staged
/// byte for byte, and strictly reopens through the staged composer's
/// owner-only codec before any timed child.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedOwnerEvidence {
    owner: Token,
    source: RepositoryArtifact,
    staged: ArtifactIdentity,
    reopen: ArtifactIdentity,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CampaignConfig {
    schema: String,
    campaign_id: Token,
    channels: SessionChannels,
    identity: ResumeIdentity,
    manifests: Vec<OwnerManifest>,
    processes: Vec<ProcessDescriptor>,
    runtime: CanonicalJson,
    protocol: ArtifactIdentity,
    receipt: String,
    affinity: CpuAffinity,
    source_tree: String,
    producing_manifest: ArtifactIdentity,
    build_inputs: BTreeMap<String, String>,
    preflight_reports: BTreeMap<String, ArtifactIdentity>,
    host_admission_policy: HostAdmissionPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    imported_owners: Vec<ImportedOwnerEvidence>,
    /// The fixture generator each measured owner's capability report states.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fixture_generators: BTreeMap<String, FixtureGenerator>,
}
/// The fixture generator the capability report `evidence` states.
fn stated_generator(evidence: &CanonicalJson) -> io::Result<FixtureGenerator> {
    let report: Value = serde_json::from_str(evidence.as_str()).map_err(invalid)?;
    serde_json::from_value(report.get("rng").cloned().unwrap_or(Value::Null)).map_err(|error| {
        invalid(format!(
            "capability report names no fixture generator: {error}"
        ))
    })
}
fn process(config: &CampaignConfig, id: &str) -> io::Result<ProcessDescriptor> {
    config
        .processes
        .iter()
        .find(|p| p.id.as_str() == id)
        .cloned()
        .ok_or_else(|| invalid("unknown staged process"))
}
fn operation(
    process: &ProcessDescriptor,
    request: &OwnerOperation,
    log: Option<&mut ExecutionLog>,
) -> io::Result<OwnerResponse> {
    let input = encoded(request)?;
    invoke_owner(process, request, &["--owner-operation".into()], &input, log)
}
fn invoke_owner(
    process: &ProcessDescriptor,
    request: &OwnerOperation,
    arguments: &[String],
    input: &[u8],
    mut log: Option<&mut ExecutionLog>,
) -> io::Result<OwnerResponse> {
    let mut start_sequence = None;
    if let Some(log) = log.as_mut() {
        record_budget(log, "before-launch", process.id.as_str(), None)?;
        // The exit names the start record itself, not the budget diagnostic
        // journaled before it.
        start_sequence = Some(log.next_sequence());
        log.append(JournalEvent::OrchestrationStart,None,json!({"kind":"orchestration-start","process":process.id,"request_sha256":Sha256Digest::of(input),"arguments":arguments}))?;
    }
    let result = run_process(
        process.command(arguments)?,
        input,
        Duration::from_secs(CHILD_TIMEOUT_SECONDS),
        Duration::from_secs(CHILD_KILL_GRACE_SECONDS),
        |_| Ok(()),
        |_| Ok(()),
    )?;
    if let Some(log) = log.as_mut() {
        log.append(JournalEvent::OrchestrationExit,None,json!({"kind":"orchestration-exit","start_sequence":start_sequence,"process":process.id,"outcome":result.outcome,"stdout_sha256":Sha256Digest::of(&result.stdout),"stderr_sha256":Sha256Digest::of(&result.stderr),"stderr":result.stderr}))?;
        record_budget(log, "after-result", process.id.as_str(), None)?;
    }
    if let OwnerOperation::EmitOwner { request } = request {
        let directory = request
            .output
            .parent()
            .ok_or_else(|| invalid("owner output has no parent"))?;
        save(
            &directory.join("exit.json"),
            &json!({"outcome":result.outcome,"stdout":result.stdout,"stderr":result.stderr}),
        )?;
    }
    if !result.outcome.accepts_result()? {
        return Err(invalid("owner orchestration failed"));
    }
    if let Some(error) = result.callback_error {
        return Err(error);
    }
    transport::parse_result(std::str::from_utf8(&result.stdout).map_err(invalid)?).map_err(invalid)
}
fn verify_report_response(label: &str, response: &OwnerResponse) -> io::Result<()> {
    let valid = match response {
        OwnerResponse::SelfCheck { .. } => label.ends_with("self-check"),
        OwnerResponse::ListGrid { .. } => label.ends_with("list-grid"),
        OwnerResponse::CapabilityReport { .. } => label.ends_with("capability-report"),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(invalid("staged CLI returned the wrong reporting mode"))
    }
}
fn report_cli(
    process: &ProcessDescriptor,
    label: &str,
    log: Option<&mut ExecutionLog>,
) -> io::Result<OwnerResponse> {
    let request = match label {
        "self-check" => OwnerOperation::SelfCheck,
        "list-grid" => OwnerOperation::ListGrid,
        "capability-report" => OwnerOperation::CapabilityReport,
        _ => return Err(invalid("unknown staged CLI reporting mode")),
    };
    let response = invoke_owner(process, &request, &[format!("--{label}")], b"", log)?;
    verify_report_response(label, &response)?;
    Ok(response)
}
/// The host facts, beside the checkout status the caller observed.
fn host_runtime(receipt: &str, source_dirty: bool) -> io::Result<MeasurementRuntime> {
    let cpu = fs::read_to_string("/proc/cpuinfo")?;
    let value = |key: &str| {
        cpu.lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                (name.trim() == key).then(|| value.trim().to_owned())
            })
            .ok_or_else(|| invalid(format!("missing {key}")))
    };
    let mut governors = BTreeMap::new();
    for cpu in fs::read_dir("/sys/devices/system/cpu")? {
        let path = cpu?.path();
        let file = path.join("cpufreq/scaling_governor");
        if let Ok(governor) = fs::read_to_string(&file) {
            governors.insert(
                path.file_name().unwrap().to_string_lossy().into_owned(),
                governor.trim().to_owned(),
            );
        }
    }
    if governors.is_empty() {
        return Err(invalid("CPU governor observation unavailable"));
    }
    Ok(MeasurementRuntime {
        source_dirty,
        toolchain: command_text("rustc", &["+1.95.0", "--version"])?,
        cpu_model: value("model name")?,
        cpu_features: value("flags")?
            .split_whitespace()
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect(),
        os_kernel: command_text("uname", &["-sr"])?,
        governor: serde_json::to_string(&governors).map_err(invalid)?,
        receipt: receipt.into(),
    })
}
/// The checkout's revision, tree and whether it carries uncommitted changes,
/// recorded as rebuild pointers; none decides a start or a resume.
fn source_state() -> io::Result<(String, String, bool)> {
    Ok((
        command_text("git", &["rev-parse", "HEAD"])?,
        command_text("git", &["rev-parse", "HEAD^{tree}"])?,
        !command_text("git", &["status", "--porcelain", "--untracked-files=all"])?.is_empty(),
    ))
}
/// Whether `observed` is the host and toolchain `recorded` states. The
/// checkout status is an observation and takes no part.
fn same_host(observed: MeasurementRuntime, recorded: &MeasurementRuntime) -> bool {
    MeasurementRuntime {
        source_dirty: recorded.source_dirty,
        ..observed
    } == *recorded
}
/// The checkout a campaign records as its rebuild pointer: the revision and
/// whether it carried uncommitted changes.
#[derive(Clone, Copy)]
struct RecordedSource<'a> {
    revision: &'a str,
    dirty: bool,
}
impl<'a> RecordedSource<'a> {
    fn of(revision: &'a str, runtime: &CanonicalJson) -> io::Result<Self> {
        Ok(Self {
            revision,
            dirty: runtime.decode::<MeasurementRuntime>()?.source_dirty,
        })
    }
}
/// Refuses unless `observed` carries the `recorded` digest of every `kind`
/// input, naming the first input that differs.
fn require_recorded(
    kind: &str,
    observed: &BTreeMap<String, String>,
    recorded: &BTreeMap<String, String>,
) -> io::Result<()> {
    let digest = |map: &BTreeMap<String, String>, path: &str| {
        map.get(path).map_or("absent", String::as_str).to_owned()
    };
    match observed
        .keys()
        .chain(recorded.keys())
        .find(|path| observed.get(*path) != recorded.get(*path))
    {
        None => Ok(()),
        Some(path) => Err(invalid(format!(
            "{kind} {path} changed: recorded {}, observed {}",
            digest(recorded, path),
            digest(observed, path)
        ))),
    }
}
/// Refuses a resume unless the behavior and lifecycle sources under `root`
/// carry the recorded digests. The other build inputs, the producing manifest
/// and Git state take no part: the staged executable digests bind what was
/// built from them.
fn require_behavior_sources(
    root: &Path,
    manifest: &str,
    behavior: &BTreeMap<String, String>,
    lifecycle: &str,
) -> io::Result<()> {
    let producing = ProducingInputs::read_at(root, manifest)?;
    require_recorded(
        "behavior source",
        &ProducingInputs::hashes_at(root, &producing.behavior_sources)?,
        behavior,
    )?;
    let observed = Sha256Digest::of(&encoded(&ProducingInputs::hashes_at(
        root,
        &producing.lifecycle_sources,
    )?)?);
    if observed.as_str() != lifecycle {
        return Err(invalid(format!(
            "lifecycle sources changed: recorded {lifecycle}, observed {}",
            observed.as_str()
        )));
    }
    Ok(())
}
fn verify_config(config: &CampaignConfig) -> io::Result<()> {
    let declaration =
        CampaignDeclaration::for_campaign(Path::new("."), config.campaign_id.as_str())?;
    if config.schema != "tuning-extent-campaign-v1"
        || config.manifests.len() != declaration.measured_owners.len()
    {
        return Err(invalid("campaign schema/owner mismatch"));
    }
    config.channels.validate()?;
    require_affinity(&config.affinity, &CpuAffinity::observe()?)?;
    let staging: StagingManifest = read_json(&config.channels.stage.join("staging-manifest.json"))?;
    validate_build_source_observations(&config.channels.stage, &staging)?;
    require_behavior_sources(
        Path::new("."),
        &declaration.producing_manifest,
        &config.identity.behavior_sha256,
        config.identity.lifecycle_behavior_sha256.as_str(),
    )?;
    declaration.recorded_in(&config.identity.behavior_sha256)?;
    if config.affinity.host_identity()? != config.identity.host_identity
        || !same_host(
            host_runtime(&config.receipt, source_state()?.2)?,
            &config.runtime.decode()?,
        )
    {
        return Err(invalid("host/toolchain/governor identity changed"));
    }
    for p in &config.processes {
        p.verify_staged()?;
    }
    if artifact(&env::current_exe()?)?.sha256
        != artifact(&process(config, "driver")?.executable)?.sha256
    {
        return Err(invalid(
            "executing driver differs from staged driver identity",
        ));
    }

    for (m, declared) in config.manifests.iter().zip(&declaration.measured_owners) {
        m.validate()?;
        if m.campaign_id != config.campaign_id
            || m.owner != declared.owner
            || m.counts != DeclaredCounts::for_cells(declared.cells)?
            || m.processes.len() != 1
            || !config.processes.contains(&m.processes[0])
        {
            return Err(invalid("owner manifest campaign/process/count mismatch"));
        }
    }
    verify_imported_owners(config, &declaration)?;
    let ordered = Sha256Digest::of(&encoded(
        &config
            .manifests
            .iter()
            .map(|m| &m.ordered_units)
            .collect::<Vec<_>>(),
    )?);
    let descriptors = Sha256Digest::of(&encoded(&config.processes)?);
    let executables: BTreeMap<String, String> = config
        .processes
        .iter()
        .map(|p| (p.id.as_str().into(), p.executable_sha256.as_str().into()))
        .collect();
    if ordered.as_str() != config.identity.ordered_work_manifest_sha256
        || descriptors.as_str() != config.identity.process_descriptors_sha256
        || executables != config.identity.executable_sha256
        || config.protocol.sha256.as_str() != config.identity.protocol_digest
    {
        return Err(invalid(
            "campaign immutable identity disagrees with manifests/processes",
        ));
    }
    if config.protocol.path != fs::canonicalize(&declaration.protocol)? {
        return Err(invalid("campaign protocol differs from the declaration"));
    }
    if artifact(&config.protocol.path)? != config.protocol {
        return Err(invalid("protocol changed"));
    }
    if config.host_admission_policy != HostAdmissionPolicy::declared() {
        return Err(invalid(
            "host admission policy differs from the declaration",
        ));
    }
    validate_preflight_identities(
        &config.channels.stage,
        &config.preflight_reports,
        &declaration,
    )?;
    for (name, saved) in &config.preflight_reports {
        if artifact(&saved.path)? != *saved {
            return Err(invalid("saved staged CLI preflight changed"));
        }
        let response: OwnerResponse = read_json(&saved.path)?;
        verify_report_response(name, &response)?;
    }
    Ok(())
}

/// Requires each declared imported owner's evidence: the committed envelope
/// still has its declared digest, the staged copy is byte-identical at its
/// canonical stage path, and the strict-reopen record is unchanged.
fn verify_imported_owners(
    config: &CampaignConfig,
    declaration: &CampaignDeclaration,
) -> io::Result<()> {
    if config.imported_owners.len() != declaration.imported_owners.len() {
        return Err(invalid(
            "imported owner evidence differs from the declaration",
        ));
    }
    for (evidence, declared) in config
        .imported_owners
        .iter()
        .zip(&declaration.imported_owners)
    {
        let bytes = declared.envelope.read(Path::new("."))?;
        let staged = config.channels.stage.join(declared.name.envelope());
        if evidence.owner != declared.owner
            || evidence.source != declared.envelope
            || evidence.staged.path != staged
            || artifact(&staged)? != evidence.staged
            || evidence.staged.sha256 != Sha256Digest::of(&bytes)
            || artifact(&evidence.reopen.path)? != evidence.reopen
        {
            return Err(invalid("imported owner evidence changed"));
        }
    }
    Ok(())
}

/// The canonical section wrapper `section` of an envelope document.
fn section_wrapper(document: &[u8], section: &str) -> io::Result<Value> {
    let envelope: Value = serde_json::from_slice(document).map_err(invalid)?;
    envelope
        .get("sections")
        .and_then(|sections| sections.get(section))
        .cloned()
        .ok_or_else(|| invalid(format!("envelope lacks section {section}")))
}

/// Verifies and stages one declared imported owner before any timed child.
///
/// The committed envelope must have its declared digest and carry its
/// declared section. Its bytes are staged as `<name>-owner.json`, the composition input, and the staged
/// composer then strictly reopens the staged copy with the owner-only codec
/// by composing it with a conservative probe of every other required owner.
/// The composer runs are journaled verification actions; their outputs are
/// evidence only.
fn import_owner(
    root: &Path,
    channels: &SessionChannels,
    campaign_id: &Token,
    source: RecordedSource,
    composer: &ProcessDescriptor,
    imported: &ImportedOwner,
    log: &mut ExecutionLog,
) -> io::Result<ImportedOwnerEvidence> {
    let stage = &channels.stage;
    let bytes = imported.envelope.read(root)?;
    let wrapper = section_wrapper(&bytes, &imported.section)?;
    let staged = publish_artifact(stage, &stage.join(imported.name.envelope()), &bytes)?;
    let root = stage.join("imported");
    fs::create_dir_all(&root)?;
    File::open(stage)?.sync_all()?;
    let directory = root.join(format!(
        "{}-{}-{}",
        imported.name.as_str(),
        log.session_id(),
        log.next_sequence()
    ));
    fs::create_dir(&directory)?;
    File::open(&root)?.sync_all()?;
    let probes: Vec<(Owner, PathBuf)> = Owner::ALL
        .into_iter()
        .filter(|owner| owner.required() && *owner != imported.name)
        .map(|owner| {
            (
                owner,
                directory.join(format!("probe-{}.json", owner.as_str())),
            )
        })
        .collect();
    let probe_complete = directory.join("probe-complete.json");
    let path_text = |path: &Path| -> io::Result<String> {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("non-UTF-8 stage path"))
    };
    let tail = vec![
        campaign_id.as_str().to_owned(),
        utc()?,
        source.revision.to_owned(),
        source.dirty.to_string(),
        composer.executable_sha256.as_str().to_owned(),
    ];
    let mut commands = Vec::new();
    let mut complete_args = vec!["complete".to_owned()];
    for owner in Owner::ALL {
        if owner == imported.name {
            complete_args.push(path_text(&staged.path)?);
        } else if let Some((_, probe)) = probes.iter().find(|(probed, _)| *probed == owner) {
            let mut args = vec![format!("{}-owner", owner.as_str()), path_text(probe)?];
            args.extend(tail.iter().cloned());
            commands.push(args);
            complete_args.push(path_text(probe)?);
        }
    }
    complete_args.push(path_text(&probe_complete)?);
    complete_args.extend(tail);
    commands.push(complete_args);
    let mut runs = Vec::new();
    for (index, args) in commands.into_iter().enumerate() {
        let request = save(
            &directory.join(format!("request-{index}.json")),
            &json!({"schema":"tuning-campaign-imported-owner-request-v1","process":composer,"args":args}),
        )?;
        record_budget(log, "before-launch", composer.id.as_str(), None)?;
        log.append(
            JournalEvent::OrchestrationStart,
            None,
            json!({"kind":"orchestration-start","process":"composer","request":request}),
        )?;
        let result = run_process(
            composer.command(&args)?,
            b"",
            Duration::from_secs(CHILD_TIMEOUT_SECONDS),
            Duration::from_secs(CHILD_KILL_GRACE_SECONDS),
            |_| Ok(()),
            |_| Ok(()),
        )?;
        let exit = save(
            &directory.join(format!("exit-{index}.json")),
            &json!({"outcome":result.outcome,"stdout":result.stdout,"stderr":result.stderr}),
        )?;
        log.append(
            JournalEvent::OrchestrationExit,
            None,
            json!({"kind":"orchestration-exit","process":"composer","exit":exit,"outcome":result.outcome}),
        )?;
        record_budget(log, "after-result", composer.id.as_str(), None)?;
        if !result.outcome.accepts_result()? || result.callback_error.is_some() {
            return Err(invalid(
                "imported owner failed the composer's strict owner-only reopen",
            ));
        }
        runs.push(json!({"request":request,"exit":exit}));
    }
    File::open(&directory)?.sync_all()?;
    if section_wrapper(&fs::read(&probe_complete)?, &imported.section)? != wrapper {
        return Err(invalid("strict reopen changed the imported owner wrapper"));
    }
    let mut record = json!({
        "schema":"tuning-campaign-imported-owner-v1",
        "owner":imported.owner,
        "section":imported.section,
        "source":imported.envelope,
        "staged":staged,
        "wrapper_sha256":Sha256Digest::of(&encoded(&wrapper)?),
        "probe_complete":artifact(&probe_complete)?,
        "runs":runs,
    });
    for (owner, probe) in &probes {
        record[format!("probe_{}", owner.as_str())] =
            serde_json::to_value(artifact(probe)?).map_err(invalid)?;
    }
    let reopen = save(&directory.join("reopen.json"), &record)?;
    Ok(ImportedOwnerEvidence {
        owner: imported.owner.clone(),
        source: imported.envelope.clone(),
        staged,
        reopen,
    })
}

fn session_descriptor(
    config: &CampaignConfig,
    session_id: &str,
    lock: &Path,
) -> io::Result<SessionDescriptor> {
    let declaration =
        CampaignDeclaration::for_campaign(Path::new("."), config.campaign_id.as_str())?;
    Ok(SessionDescriptor {
        schema: LIFECYCLE_SCHEMA.into(),
        campaign_id: config.campaign_id.clone(),
        session_id: Token::new(session_id)?,
        preparer: ProcessIdentity::current()?,
        channels: config.channels.clone(),
        identity: config.identity.clone(),
        counts: DeclaredCounts::for_cells(declaration.total_cells())?,
        lock_path: fs::canonicalize(lock)?,
    })
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StagingManifest {
    schema: String,
    source_before: ArtifactIdentity,
    source_after: ArtifactIdentity,
    executables: BTreeMap<Token, ArtifactIdentity>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildSourceObservation {
    schema: String,
    phase: String,
    source_revision: String,
    source_tree: String,
    porcelain: String,
}
fn validate_canonical_stage_artifact(
    stage: &Path,
    identity: &ArtifactIdentity,
    relative_path: &str,
    description: &str,
) -> io::Result<()> {
    let stage = fs::canonicalize(stage)?;
    let expected = stage.join(relative_path);
    let metadata = fs::symlink_metadata(&expected)?;
    if identity.path != expected
        || !metadata.file_type().is_file()
        || metadata.file_type().is_symlink()
        || fs::canonicalize(&expected)? != expected
    {
        return Err(invalid(format!(
            "{description} must be the canonical regular stage artifact"
        )));
    }
    Ok(())
}
fn validate_build_source_observations(stage: &Path, staging: &StagingManifest) -> io::Result<()> {
    validate_canonical_stage_artifact(
        stage,
        &staging.source_before,
        "build/source-before.json",
        "pre-build source observation",
    )?;
    validate_canonical_stage_artifact(
        stage,
        &staging.source_after,
        "build/source-after.json",
        "post-build source observation",
    )?;
    let before: BuildSourceObservation = read_json(&staging.source_before.path)?;
    let after: BuildSourceObservation = read_json(&staging.source_after.path)?;
    if artifact(&staging.source_before.path)? != staging.source_before
        || artifact(&staging.source_after.path)? != staging.source_after
        || before.schema != "tuning-campaign-build-source-v1"
        || after.schema != before.schema
        || before.phase != "before-build"
        || after.phase != "after-build"
    {
        return Err(invalid("build source observation is not the staged one"));
    }
    Ok(())
}
fn validate_preflight_identities(
    stage: &Path,
    reports: &BTreeMap<String, ArtifactIdentity>,
    declaration: &CampaignDeclaration,
) -> io::Result<()> {
    let expected_reports: std::collections::BTreeSet<_> = declaration
        .measured_owners
        .iter()
        .flat_map(|owner| {
            ["self-check", "list-grid", "capability-report"]
                .map(move |mode| format!("{}-{mode}", owner.name.as_str()))
        })
        .collect();
    if reports
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        != expected_reports
    {
        return Err(invalid("saved CLI preflight coverage mismatch"));
    }
    for (name, saved) in reports {
        validate_canonical_stage_artifact(
            stage,
            saved,
            &format!("{name}.json"),
            "staged CLI preflight report",
        )?;
    }
    Ok(())
}
fn stage_executables(
    stage: &Path,
    input: &Path,
    declaration: &CampaignDeclaration,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let staging: StagingManifest = read_json(input)?;
    if staging.schema != "tuning-campaign-staging-v1"
        || staging
            .executables
            .keys()
            .map(Token::as_str)
            .collect::<Vec<_>>()
            != declaration.executables()
    {
        return Err(invalid("staging executable identity mismatch"));
    }
    validate_build_source_observations(stage, &staging)?;
    let bin = stage.join("bin");
    fs::create_dir_all(&bin)?;
    File::open(stage)?.sync_all()?;
    for (name, source) in &staging.executables {
        if artifact(&source.path)? != *source {
            return Err(invalid("built executable changed during staging"));
        }
        let target = bin.join(name.as_str());
        publish_artifact(stage, &target, &fs::read(&source.path)?)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        File::open(&target)?.sync_all()?;
    }
    save(&stage.join("staging-manifest.json"), &staging)?;
    Ok(())
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapInputs {
    revision: String,
    tree: String,
    behavior: BTreeMap<String, String>,
    receipt: String,
    runtime: CanonicalJson,
    processes: Vec<ProcessDescriptor>,
    protocol: ArtifactIdentity,
    affinity: CpuAffinity,
    staging: ArtifactIdentity,
    producing_manifest: ArtifactIdentity,
    build_inputs: BTreeMap<String, String>,
    host_admission_policy: HostAdmissionPolicy,
}
impl BootstrapInputs {
    /// The inputs of a retry of `recorded`, the interrupted preparation this
    /// session retries. Refuses a differing staged executable or behavior
    /// source by name, then cites the checkout observations, the other build
    /// inputs and the producing manifest of `recorded`, which
    /// decide nothing, so that [`PreparationStore::begin`] compares the rest.
    fn retrying(mut self, recorded: &Self) -> io::Result<Self> {
        let executables = |inputs: &Self| -> BTreeMap<String, String> {
            inputs
                .processes
                .iter()
                .map(|p| (p.id.as_str().into(), p.executable_sha256.as_str().into()))
                .collect()
        };
        require_recorded(
            "staged executable",
            &executables(&self),
            &executables(recorded),
        )?;
        require_recorded("behavior source", &self.behavior, &recorded.behavior)?;
        self.revision.clone_from(&recorded.revision);
        self.tree.clone_from(&recorded.tree);
        self.behavior.clone_from(&recorded.behavior);
        self.producing_manifest
            .clone_from(&recorded.producing_manifest);
        self.build_inputs.clone_from(&recorded.build_inputs);
        self.runtime = CanonicalJson::from_serializable(&MeasurementRuntime {
            source_dirty: recorded
                .runtime
                .decode::<MeasurementRuntime>()?
                .source_dirty,
            ..self.runtime.decode()?
        })?;
        Ok(self)
    }
}
fn bootstrap_inputs(
    channels: &SessionChannels,
    campaign_id: &Token,
    declaration: &CampaignDeclaration,
) -> io::Result<BootstrapInputs> {
    let (revision, tree, source_dirty) = source_state()?;
    let staging: StagingManifest = read_json(&channels.stage.join("staging-manifest.json"))?;
    validate_build_source_observations(&channels.stage, &staging)?;
    let producing = ProducingInputs::read_at(Path::new("."), &declaration.producing_manifest)?;
    let behavior = ProducingInputs::hashes_at(Path::new("."), &producing.behavior_sources)?;
    let receipt = format!(
        "target/benchmarks/tuning_profiles/{}/receipt.md",
        campaign_id.as_str()
    );
    let runtime = CanonicalJson::from_serializable(&host_runtime(&receipt, source_dirty)?)?;
    let affinity = CpuAffinity::observe()?;
    let repository = fs::canonicalize(".")?;
    let mut processes = Vec::new();
    for (id, args) in declaration.processes() {
        let binary = artifact(&channels.stage.join("bin").join(&id))?;
        processes.push(ProcessDescriptor {
            id: Token::new(id)?,
            executable: binary.path,
            executable_sha256: binary.sha256,
            arguments: args,
            environment: measurement_environment(),
            working_directory: repository.clone(),
        });
    }
    Ok(BootstrapInputs {
        revision,
        tree,
        behavior,
        receipt,
        runtime,
        processes,
        protocol: artifact(&repository.join(&declaration.protocol))?,
        affinity,
        staging: artifact(&channels.stage.join("staging-manifest.json"))?,
        producing_manifest: artifact(Path::new(&declaration.producing_manifest))?,
        build_inputs: ProducingInputs::hashes_at(Path::new("."), &producing.build_inputs)?,
        host_admission_policy: HostAdmissionPolicy::declared(),
    })
}

fn validate_campaign_stage(
    stage: &Path,
    campaign_id: &str,
    declaration: &CampaignDeclaration,
) -> io::Result<()> {
    let suffix = campaign_id
        .strip_prefix(&declaration.prefix())
        .ok_or_else(|| invalid("campaign ID has the wrong issue prefix"))?;
    let (stamp, pid) = suffix
        .rsplit_once('-')
        .ok_or_else(|| invalid("campaign ID lacks launcher PID"))?;
    // Lowercase `t`/`z` keep the ID a valid `ProfileId`; the owners reject any
    // other ID when the campaign manifest is built, before any timed cell.
    if stamp.len() != 16
        || stamp.as_bytes().get(8) != Some(&b't')
        || !stamp[..8].bytes().all(|byte| byte.is_ascii_digit())
        || !stamp[9..15].bytes().all(|byte| byte.is_ascii_digit())
        || !stamp.ends_with('z')
        || pid.starts_with('0')
        || pid.parse::<u32>().is_err()
    {
        return Err(invalid("campaign ID is not the declared UTC/PID form"));
    }
    let expected = fs::canonicalize("/tmp")?.join(campaign_id);
    if stage != expected {
        return Err(invalid("campaign stage must be exactly /tmp/<campaign-id>"));
    }
    if let Ok(metadata) = fs::symlink_metadata(stage) {
        if metadata.file_type().is_symlink() {
            return Err(invalid("campaign stage cannot be a symlink"));
        }
    }
    Ok(())
}
fn prepare(
    stage: &Path,
    campaign_id: &str,
    session_id: &str,
    lock: &Path,
    staging: Option<&Path>,
) -> io::Result<()> {
    let declaration = CampaignDeclaration::for_campaign(Path::new("."), campaign_id)?;
    validate_campaign_stage(stage, campaign_id, &declaration)?;
    if !stage.exists() {
        fs::create_dir(stage)?;
        File::open("/tmp")?.sync_all()?;
    }
    let channels = SessionChannels::for_stage(stage)?;
    if let Some(input) = staging {
        stage_executables(&channels.stage, input, &declaration)?;
    }
    if channels.stage.join("campaign.json").exists() {
        verify_config(&read_json::<CampaignConfig>(
            &channels.stage.join("campaign.json"),
        )?)?;
    }
    if let Some((store, mut checkpoints, mut log)) =
        PreparationStore::resume_pending(&channels.stage)?
    {
        if store.descriptor().campaign_id.as_str() != campaign_id
            || store.descriptor().session_id.as_str() != session_id
        {
            return Err(invalid("pending preparation handoff identity mismatch"));
        }
        let config: CampaignConfig = read_json(&channels.stage.join("campaign.json"))?;
        verify_config(&config)?;
        acknowledge_pending_recovery(&mut log, &mut checkpoints, &config.campaign_id)?;
        reconcile_campaign_checkpoints(&mut log, &checkpoints, &resolved_manifests(&config)?)?;
        store.announce_prepared(&mut log, &mut io::stdout().lock())?;
        println!(
            "GF2_CAMPAIGN_SESSION={}",
            store.descriptor().session_id.as_str()
        );
        return Ok(());
    }
    if channels.stage.join("active-session.json").exists() {
        recover(&channels.stage)?;
    }
    let campaign_id = Token::new(campaign_id)?;
    if campaign_complete(&channels, &campaign_id)? {
        return Err(invalid(
            "campaign is complete; generated profiles remain in its stage",
        ));
    }
    let session_id = Token::new(session_id)?;
    let mut inputs = bootstrap_inputs(&channels, &campaign_id, &declaration)?;
    if let Some(recorded) = PreparationStore::interrupted_inputs(&channels, &session_id)? {
        inputs = inputs.retrying(&recorded.decode()?)?;
    }
    let preparation = PreparationStore::begin(
        channels.clone(),
        campaign_id.clone(),
        session_id,
        fs::canonicalize(lock)?,
        CanonicalJson::from_serializable(&inputs)?,
    )?;
    let mut log = preparation.open_log()?;
    log.announce(io::stdout().lock())?;
    log.append(
        JournalEvent::DriverDiagnostic,
        None,
        json!({"kind":"cpu-affinity","phase":"preparation","observed":inputs.affinity}),
    )?;
    let BootstrapInputs {
        revision,
        tree,
        behavior,
        receipt,
        runtime,
        processes,
        protocol,
        affinity,
        producing_manifest,
        build_inputs,
        ..
    } = inputs;
    let config_path = channels.stage.join("campaign.json");
    let config: CampaignConfig = if config_path.exists() {
        let config: CampaignConfig = read_json(&config_path)?;
        if config.campaign_id != campaign_id {
            return Err(invalid("campaign identity mismatch"));
        }
        verify_config(&config)?;
        config
    } else {
        let mut request = ManifestRequest {
            campaign_id: campaign_id.clone(),
            protocol_sha256: protocol.sha256.clone(),
            channels: channels.clone(),
            processes: processes.clone(),
        };
        let mut manifests = Vec::new();
        let mut preflight_reports = BTreeMap::new();
        let mut fixture_generators = BTreeMap::new();
        for (i, owner) in declaration.measured_owners.iter().enumerate() {
            let name = owner.name.as_str();
            request.processes = vec![processes[i].clone()];
            for label in ["self-check", "list-grid", "capability-report"] {
                let response = report_cli(&processes[i], label, Some(&mut log))?;
                if let OwnerResponse::CapabilityReport { evidence } = &response {
                    fixture_generators.insert(name.to_owned(), stated_generator(evidence)?);
                }
                let key = format!("{name}-{label}");
                let saved = save(&channels.stage.join(format!("{key}.json")), &response)?;
                if preflight_reports.insert(key, saved).is_some() {
                    return Err(invalid("duplicate staged CLI preflight report"));
                }
            }
            let OwnerResponse::CampaignManifest { manifest } = operation(
                &processes[i],
                &OwnerOperation::CampaignManifest {
                    request: request.clone(),
                },
                Some(&mut log),
            )?
            else {
                return Err(invalid("owner did not return manifest"));
            };
            save(
                &channels.stage.join(format!("{name}-manifest.json")),
                &manifest,
            )?;
            manifests.push(*manifest);
        }
        let composer = processes
            .iter()
            .find(|process| process.id.as_str() == "composer")
            .ok_or_else(|| invalid("composer is not staged"))?;
        let imported_owners = declaration
            .imported_owners
            .iter()
            .map(|imported| {
                import_owner(
                    Path::new("."),
                    &channels,
                    &campaign_id,
                    RecordedSource::of(&revision, &runtime)?,
                    composer,
                    imported,
                    &mut log,
                )
            })
            .collect::<io::Result<Vec<_>>>()?;
        let producing = ProducingInputs::read_at(Path::new("."), &declaration.producing_manifest)?;
        let lifecycle_behavior =
            ProducingInputs::hashes_at(Path::new("."), &producing.lifecycle_sources)?;
        let identity = ResumeIdentity {
            protocol_digest: protocol.sha256.as_str().into(),
            source_revision: revision,
            source_sha256: Sha256Digest::of(tree.as_bytes()).as_str().into(),
            ordered_work_manifest_sha256: Sha256Digest::of(&encoded(
                &manifests
                    .iter()
                    .map(|m| &m.ordered_units)
                    .collect::<Vec<_>>(),
            )?)
            .as_str()
            .into(),
            process_descriptors_sha256: Sha256Digest::of(&encoded(&processes)?).as_str().into(),
            executable_sha256: processes
                .iter()
                .map(|p| (p.id.as_str().into(), p.executable_sha256.as_str().into()))
                .collect(),
            behavior_sha256: behavior.clone(),
            lifecycle_schema: LIFECYCLE_SCHEMA.into(),
            lifecycle_behavior_sha256: Sha256Digest::of(&encoded(&lifecycle_behavior)?)
                .as_str()
                .into(),
            feature_contract: FEATURE_CONTRACT.into(),
            thread_contract: THREAD_CONTRACT.into(),
            host_identity: CpuAffinity::observe()?.host_identity()?,
        };
        let config = CampaignConfig {
            schema: "tuning-extent-campaign-v1".into(),
            campaign_id,
            channels: channels.clone(),
            identity,
            manifests,
            processes,
            runtime,
            protocol,
            receipt,
            affinity: affinity.clone(),
            source_tree: tree,
            producing_manifest,
            build_inputs,
            preflight_reports,
            fixture_generators,
            host_admission_policy: HostAdmissionPolicy::declared(),
            imported_owners,
        };

        verify_config(&config)?;
        save(&config_path, &config)?;
        config
    };
    require_affinity(&config.affinity, &affinity)?;
    let mut descriptor = session_descriptor(&config, preparation.session_id().as_str(), lock)?;
    descriptor.preparer = preparation.preparer().clone();
    let (store, mut checkpoints) =
        preparation.finish(descriptor, artifact(&config_path)?, &mut log)?;
    acknowledge_pending_recovery(&mut log, &mut checkpoints, &config.campaign_id)?;
    reconcile_campaign_checkpoints(&mut log, &checkpoints, &resolved_manifests(&config)?)?;
    store.announce_prepared(&mut log, &mut io::stdout().lock())?;
    println!(
        "GF2_CAMPAIGN_SESSION={}",
        store.descriptor().session_id.as_str()
    );
    Ok(())
}
fn resolved_manifests(config: &CampaignConfig) -> io::Result<Vec<OwnerManifest>> {
    let mut manifests = config.manifests.clone();
    let stage = &config.channels.stage;
    if stage.join("derived-manifest.json").exists() {
        let request: DeriveManifestRequest = read_json(&stage.join("derived-request.json"))?;
        let derived: DerivedManifest = read_json(&stage.join("derived-manifest.json"))?;
        if artifact(&request.accepted_inputs.path)? != request.accepted_inputs {
            return Err(invalid("derived input changed"));
        }
        manifests[0] = manifests[0].apply_derivation(&request, &derived)?;
        if stage.join("core-resolved-manifest.json").exists()
            && read_json::<OwnerManifest>(&stage.join("core-resolved-manifest.json"))?
                != manifests[0]
        {
            return Err(invalid("resolved manifest differs from derivation"));
        }
    }
    Ok(manifests)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum UnitBoundary {
    Completion,
    Exit,
    Validation,
}
fn bounded_unit(
    config: &CampaignConfig,
    unit: &LaunchUnit,
    log: &mut ExecutionLog,
    checkpoints: &mut CheckpointStore,
) -> io::Result<AcceptedResult> {
    bounded_unit_with_hook(config, unit, log, checkpoints, |_| Ok(()))
}
fn bounded_unit_with_hook(
    config: &CampaignConfig,
    unit: &LaunchUnit,
    log: &mut ExecutionLog,
    checkpoints: &mut CheckpointStore,
    mut hook: impl FnMut(UnitBoundary) -> io::Result<()>,
) -> io::Result<AcceptedResult> {
    let process = process(config, unit.process.as_str())?;
    record_budget(log, "before-launch", process.id.as_str(), Some(&unit.key))?;
    let attempt_token = Token::new(format!("attempt-{}", log.next_sequence()))?;
    log.append(
        JournalEvent::CellStart,
        Some(serde_json::to_value(&unit.identity).map_err(invalid)?),
        json!({"key":unit.key,"ordinal":unit.ordinal}),
    )?;
    let state = std::cell::RefCell::new((log, None::<ChildAttempt>, Vec::<u8>::new()));
    let result = run_process(
        process.command(&process.arguments)?,
        unit.case.as_str().as_bytes(),
        Duration::from_secs(CHILD_TIMEOUT_SECONDS),
        Duration::from_secs(CHILD_KILL_GRACE_SECONDS),
        |pid| {
            let mut state = state.borrow_mut();
            state.1 = Some(ChildAttempt::start(
                state.0,
                unit.clone(),
                attempt_token.clone(),
                pid,
            )?);
            Ok(())
        },
        |bytes| {
            let mut state = state.borrow_mut();
            state.2.extend_from_slice(bytes);
            while let Some(end) = state.2.iter().position(|b| *b == b'\n') {
                let line: Vec<_> = state.2.drain(..=end).collect();
                let (log, attempt, _) = &mut *state;
                match std::str::from_utf8(&line[..line.len() - 1]) {
                    Ok(line) => attempt
                        .as_mut()
                        .ok_or_else(|| invalid("stderr before spawn"))?
                        .stderr_line(log, line)?,
                    Err(e) => {
                        log.append(
                            JournalEvent::DriverDiagnostic,
                            Some(serde_json::to_value(&unit.identity).map_err(invalid)?),
                            json!({"attempt":attempt_token,"raw_bytes":line}),
                        )?;
                        return Err(invalid(e));
                    }
                }
            }
            Ok(())
        },
    )?;
    let (log, attempt, pending) = state.into_inner();
    record_budget(log, "after-result", process.id.as_str(), Some(&unit.key))?;
    let raw_root = config.channels.stage.join("raw-attempts");
    fs::create_dir_all(&raw_root)?;
    File::open(&config.channels.stage)?.sync_all()?;
    let stdout_artifact = publish_artifact(
        &config.channels.stage,
        &raw_root.join(format!(
            "{}-{}.stdout",
            log.session_id(),
            attempt_token.as_str()
        )),
        &result.stdout,
    )?;
    let stderr_artifact = publish_artifact(
        &config.channels.stage,
        &raw_root.join(format!(
            "{}-{}.stderr",
            log.session_id(),
            attempt_token.as_str()
        )),
        &result.stderr,
    )?;
    let mut attempt = attempt.ok_or_else(|| invalid("missing attempt"))?;
    let completion = ChildCompletionEvidence::new(
        unit,
        attempt_token.clone(),
        result.outcome.clone(),
        stdout_artifact,
        stderr_artifact,
        result.callback_error.as_ref().map(ToString::to_string),
    )?;
    attempt.record_completion(log, &completion)?;
    hook(UnitBoundary::Completion)?;
    if !pending.is_empty() {
        log.append(
            JournalEvent::DriverDiagnostic,
            Some(serde_json::to_value(&unit.identity).map_err(invalid)?),
            json!({"attempt":attempt_token,"unterminated_stderr_bytes":pending}),
        )?;
    }
    let parsed = attempt
        .exited(
            log,
            result.outcome,
            &result.stdout,
            Sha256Digest::of(&result.stderr),
        )
        .cloned();
    if let Some(error) = result.callback_error {
        return Err(error);
    }
    if !pending.is_empty() {
        return Err(invalid("unterminated child stderr record"));
    }
    let child = parsed?;
    hook(UnitBoundary::Exit)?;
    let response = operation(
        &process,
        &OwnerOperation::ValidateResult {
            unit: Box::new(unit.clone()),
            result: Box::new(child.clone()),
        },
        Some(log),
    )?;
    attempt.owner_validated(log, &response)?;
    hook(UnitBoundary::Validation)?;
    let accepted = accept_checkpoint(log, checkpoints, unit, &child)?;
    log.append(
        JournalEvent::CellComplete,
        Some(serde_json::to_value(&unit.identity).map_err(invalid)?),
        json!({"key":unit.key,"checkpoint_sha256":accepted.sha256}),
    )?;
    Ok(AcceptedResult {
        unit: unit.clone(),
        result: child,
        checkpoint_sha256: Sha256Digest::new(accepted.sha256)?,
    })
}
fn derive(
    config: &CampaignConfig,
    core: &OwnerManifest,
    bundle: &AcceptedResultsBundle,
    log: &mut ExecutionLog,
) -> io::Result<OwnerManifest> {
    let stage = &config.channels.stage;
    let input = save(&stage.join("core-derivation-input.json"), bundle)?;
    let reserved_units = core
        .ordered_units
        .iter()
        .filter(|u| u.identity.phase.as_str() == "m4rm-joint")
        .cloned()
        .collect::<Vec<_>>();
    if reserved_units.len() != 144 {
        return Err(invalid("wrong predeclared conditional slots"));
    }
    let request = DeriveManifestRequest {
        campaign_id: config.campaign_id.clone(),
        original_manifest_sha256: core.manifest_sha256.clone(),
        reserved_units,
        accepted_inputs: input,
    };
    save(&stage.join("derived-request.json"), &request)?;
    let OwnerResponse::DeriveManifest { manifest } = operation(
        &process(config, "core-producer")?,
        &OwnerOperation::DeriveManifest {
            request: request.clone(),
        },
        Some(log),
    )?
    else {
        return Err(invalid("derivation returned wrong response"));
    };
    manifest.validate(&request)?;
    save(&stage.join("derived-manifest.json"), &manifest)?;
    let resolved = core.apply_derivation(&request, &manifest)?;
    save(&stage.join("core-resolved-manifest.json"), &resolved)?;
    Ok(resolved)
}
fn make_receipt(
    config: &CampaignConfig,
    declaration: &CampaignDeclaration,
    bundles: &[AcceptedResultsBundle],
    responses: &[OwnerResponse],
) -> io::Result<()> {
    let stage = &config.channels.stage;
    let records = ExecutionLog::validate_prefix(
        &fs::read(&config.channels.execution_log)?,
        config.campaign_id.as_str(),
    )?;
    let counts = DeclaredCounts::for_cells(config.manifests.iter().map(|m| m.counts.cells).sum())?;
    let attempts = records
        .iter()
        .filter(|r| r.event == JournalEvent::ChildSpawn)
        .count();
    let orchestration = records
        .iter()
        .filter(|r| r.details.get("kind").and_then(Value::as_str) == Some("orchestration-start"))
        .count();
    let sessions = records
        .iter()
        .filter(|r| r.event == JournalEvent::SessionPrepared)
        .count();
    let artifacts:Vec<_>=bundles.iter().flat_map(|b| b.accepted.iter()).map(|entry|json!({"key":entry.unit.key,"path":config.channels.checkpoints.join("units").join(format!("{}.json",Sha256Digest::of(entry.unit.key.as_str().as_bytes()).as_str())),"sha256":entry.checkpoint_sha256})).collect();
    let proposed_projection = json!({"schema":"tuning-campaign-receipt-projection-v1","campaign_id":config.campaign_id,"protocol":config.protocol,"identity":config.identity,"runtime":config.runtime,"affinity":config.affinity,"owners":responses,"counts":counts,"attempts":attempts,"orchestration":orchestration,"sessions":sessions,"raw_artifacts":artifacts,"journal_sequence":records.last().map(|record|record.sequence),"raw_keys":bundles.iter().flat_map(|b|b.accepted.iter().map(|r|r.unit.key.clone())).collect::<Vec<_>>()});
    let projection: Value = if stage.join("receipt-projection.json").exists() {
        read_json(&stage.join("receipt-projection.json"))?
    } else {
        proposed_projection
    };
    let attempts = projection
        .get("attempts")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("receipt attempts missing"))?;
    let orchestration = projection
        .get("orchestration")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("receipt orchestration missing"))?;
    let sessions = projection
        .get("sessions")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("receipt session count missing"))?;
    save(&stage.join("receipt-projection.json"), &projection)?;
    let facts = ReceiptFacts::new(
        config,
        declaration,
        counts,
        [attempts, orchestration, sessions],
    )?;
    publish_receipt_documents(
        stage,
        &facts,
        bundles
            .iter()
            .flat_map(|b| b.accepted.iter().map(|r| &r.unit)),
        responses,
    )
}
/// Publishes the run raw result index and complete owner decisions, then
/// the receipt that pins both by digest.
fn publish_receipt_documents<'a>(
    stage: &Path,
    facts: &ReceiptFacts,
    units: impl Iterator<Item = &'a LaunchUnit>,
    responses: &[OwnerResponse],
) -> io::Result<()> {
    let index = raw_result_index(units);
    publish_artifact(stage, &stage.join(RAW_RESULT_INDEX), index.as_bytes())?;
    let decisions = encoded(&responses)?;
    publish_artifact(stage, &stage.join(OWNER_DECISIONS), &decisions)?;
    let receipt = render_receipt(facts, stage, responses, index.as_bytes(), &decisions)?;
    publish_artifact(stage, &stage.join("receipt.md"), receipt.as_bytes())?;
    Ok(())
}
/// Stage file listing every accepted raw key; archived beside the checkpoints
/// so the run receipt stays bounded by the declared grid.
const RAW_RESULT_INDEX: &str = "raw-result-index.md";
/// Stage file holding the complete owner responses, raw timing windows
/// included; archived and pinned by digest from the receipt.
const OWNER_DECISIONS: &str = "owner-decisions.json";
/// Replaces every raw `samples` array with its length as `sample_count`. The
/// surrounding summaries (medians, spreads, selections, ties, fallbacks and
/// curve flags) stay unchanged.
fn summarize_samples(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(count) = map.get("samples").and_then(Value::as_array).map(Vec::len) {
                map.remove("samples");
                map.insert("sample_count".into(), count.into());
            }
            map.values_mut().for_each(summarize_samples);
        }
        Value::Array(items) => items.iter_mut().for_each(summarize_samples),
        _ => {}
    }
}
/// The owner responses as the receipt shows them: each embedded decisions
/// document with its raw window arrays summarized, and each artifact named by
/// its path relative to the stage.
fn receipt_decisions(responses: &[OwnerResponse], stage: &Path) -> io::Result<Vec<Value>> {
    responses
        .iter()
        .map(|response| {
            let mut value = serde_json::to_value(response).map_err(invalid)?;
            if let Some(decisions) = value.get_mut("decisions") {
                let mut parsed: Value = serde_json::from_str(
                    decisions
                        .as_str()
                        .ok_or_else(|| invalid("owner decisions are not embedded JSON"))?,
                )
                .map_err(invalid)?;
                summarize_samples(&mut parsed);
                *decisions = Value::String(serde_json::to_string(&parsed).map_err(invalid)?);
            }
            if let Some(path) = value.pointer_mut("/artifact/path") {
                let relative = Path::new(
                    path.as_str()
                        .ok_or_else(|| invalid("owner artifact path is not text"))?,
                )
                .strip_prefix(stage)
                .map_err(|_| invalid("owner artifact lies outside the stage"))?
                .to_str()
                .ok_or_else(|| invalid("non-UTF-8 owner artifact path"))?
                .to_owned();
                *path = Value::String(relative);
            }
            Ok(value)
        })
        .collect()
}
/// One line per accepted raw key with its field, stratum, candidate and task.
fn raw_result_index<'a>(units: impl Iterator<Item = &'a LaunchUnit>) -> String {
    let mut index = String::from("# Raw result index\n\n");
    for unit in units {
        index.push_str(&format!(
            "- `{}`: `{}` / `{}` / `{}` / `{:?}`\n",
            unit.key.as_str(),
            unit.identity.field.as_str(),
            unit.identity.stratum.as_str(),
            unit.identity.candidate.as_str(),
            unit.identity.task
        ));
    }
    index
}
/// Stage files the receipt cites, with their labels, in
/// citation order. Every one is immutable once the receipt is rendered.
fn cited_sources(
    declaration: &CampaignDeclaration,
    imported: &[ImportedOwnerEvidence],
    stage: &Path,
) -> io::Result<Vec<(String, String)>> {
    let mut sources = vec![("Campaign record".to_owned(), "campaign.json".to_owned())];
    for owner in &declaration.measured_owners {
        sources.push((
            format!("{} owner manifest", owner.owner.as_str()),
            format!("{}-manifest.json", owner.name.as_str()),
        ));
    }
    if declaration.measures(Owner::Core) {
        sources.push((
            "gf2-core resolved owner manifest".to_owned(),
            "core-resolved-manifest.json".to_owned(),
        ));
    }
    for owner in &declaration.measured_owners {
        sources.push((
            format!("{} owner response", owner.owner.as_str()),
            format!("{}-owner-response.json", owner.name.as_str()),
        ));
    }
    for evidence in imported {
        let relative = evidence
            .reopen
            .path
            .strip_prefix(stage)
            .map_err(|_| invalid("imported-owner record lies outside the stage"))?
            .to_str()
            .ok_or_else(|| invalid("non-UTF-8 imported-owner record path"))?
            .to_owned();
        sources.push((
            format!("{} imported-owner reopen record", evidence.owner.as_str()),
            relative,
        ));
    }
    for (label, source) in [
        ("Composition record", "composition.json"),
        ("Checkpoint manifest", "checkpoints/manifest.json"),
        ("Receipt projection", "receipt-projection.json"),
        ("Raw result index", RAW_RESULT_INDEX),
        ("Owner decisions", OWNER_DECISIONS),
    ] {
        sources.push((label.to_owned(), source.to_owned()));
    }
    Ok(sources)
}
/// The `| label | path | SHA-256 |` rows of cited stage files, each at its
/// path relative to the stage.
fn cited_rows(stage: &Path, sources: &[(String, String)]) -> io::Result<String> {
    let mut rows = String::new();
    for (label, source) in sources {
        rows.push_str(&format!(
            "| {label} | `{source}` | `{}` |\n",
            Sha256Digest::of(&fs::read(stage.join(source))?).as_str()
        ));
    }
    Ok(rows)
}
/// Journal-derived and configuration facts the receipt states.
struct ReceiptFacts {
    campaign_id: String,
    declaration: CampaignDeclaration,
    declaration_path: String,
    declaration_sha256: Sha256Digest,
    protocol_sha256: Sha256Digest,
    source_revision: String,
    affinity: String,
    /// Owner, owner protocol, behavior token and executable digest.
    owners: Vec<[String; 4]>,
    /// Cited stage files: label and stage-relative source.
    cited: Vec<(String, String)>,
    counts: DeclaredCounts,
    attempts: u64,
    orchestration: u64,
    sessions: u64,
}
impl ReceiptFacts {
    fn new(
        config: &CampaignConfig,
        declaration: &CampaignDeclaration,
        counts: DeclaredCounts,
        [attempts, orchestration, sessions]: [u64; 3],
    ) -> io::Result<Self> {
        let (declaration_path, declaration_sha256) =
            declaration.recorded_in(&config.identity.behavior_sha256)?;
        Ok(Self {
            campaign_id: config.campaign_id.as_str().to_owned(),
            declaration: declaration.clone(),
            declaration_path: declaration_path.to_owned(),
            declaration_sha256: Sha256Digest::new(declaration_sha256)?,
            protocol_sha256: config.protocol.sha256.clone(),
            source_revision: config.identity.source_revision.clone(),
            affinity: format!("{:?}", config.affinity.cpus()),
            owners: config
                .manifests
                .iter()
                .map(|manifest| {
                    [
                        manifest.owner.as_str().to_owned(),
                        manifest.owner_protocol.as_str().to_owned(),
                        manifest.behavior_token.as_str().to_owned(),
                        manifest.processes[0].executable_sha256.as_str().to_owned(),
                    ]
                })
                .collect(),
            cited: cited_sources(declaration, &config.imported_owners, &config.channels.stage)?,
            counts,
            attempts,
            orchestration,
            sessions,
        })
    }
}
/// The receipt: fixed sections, the owner decisions with raw windows
/// summarized, and the digests of the run raw result index and complete
/// owner decisions. Its size is bounded by the declared grid, not by the
/// accepted-result or timing-window count. It names files only by
/// paths relative to the stage with their SHA-256.
fn render_receipt(
    facts: &ReceiptFacts,
    stage: &Path,
    responses: &[OwnerResponse],
    index: &[u8],
    decisions: &[u8],
) -> io::Result<String> {
    let decisions_lead = if facts.declaration.measures(Owner::Core) {
        "GEMM row/column decisions are joint; dot chunk decisions cite this campaign. Owner projections preserve ties, schedule plateaus, cross-stratum conflicts, conditional M4RM decisions and fallbacks"
    } else {
        "Owner projections preserve every field's extent decision"
    };
    let mut receipt=format!("# Extent calibration {}\n\n## Campaign identity and protocol\n\nProtocol: `{}`; SHA-256 `{}`. Declaration: `{}`; SHA-256 `{}`. Producing commit: `{}`.\n\n## Section-specific provenance and assembly\n\nThe campaign record, owner responses and composition record listed under cited evidence hold the runtime observations, executable and behavior identities, and strict codec evidence.\n\n## Grids, controls, and seed allocation\n\nThe immutable owner manifests listed under cited evidence contain every acquisition slot and opaque owner case. Each accepted payload contains its full seed, fixture, route and semantic witness.\n\n## Coverage, accounting, and resume history\n\nThe execution journal `{}`, and the checkpoint manifest are authoritative for attempts, accepted results, sessions, lock observations, censored intervals, and orchestration.\n\n## Effective routes and semantic witnesses\n\nEach accepted raw payload resolves through the run raw result index.\n\n## Raw samples and uncertainty\n\nEvery raw key resolves through the receipt projection's raw_artifacts; five timing windows, calls and elapsed nanoseconds remain in each timed record.\n\n## Argmin and threshold decisions\n\n{}:\n\n```json\n{}\n```\n\n## Owner and complete validation\n\nOwner responses record strict owner-only reopen. Composition preserves each complete section wrapper. The driver checks fresh child results and completed bundles before finalization.\n\n## Limitations\n\nMeasured choices are conditional on this host, declared grid, controls, and protocol. Unmeasured leaves remain omissions. Timing intervals are empirical measurements, not Monte Carlo probability estimates.\n\n",facts.campaign_id,facts.declaration.protocol,facts.protocol_sha256.as_str(),facts.declaration_path,facts.declaration_sha256.as_str(),facts.source_revision,"execution.log",decisions_lead,serde_json::to_string_pretty(&receipt_decisions(responses, stage)?).map_err(invalid)?);
    if !facts.declaration.imported_owners.is_empty() {
        receipt.push_str("## Imported owners\n\n");
        for imported in &facts.declaration.imported_owners {
            receipt.push_str(&format!(
                "Owner `{}` is imported unmeasured from `{}` (SHA-256 `{}`). The complete envelope carries its `{}` section wrapper unchanged.\n\n",
                imported.owner.as_str(),
                imported.envelope.path,
                imported.envelope.sha256.as_str(),
                imported.section,
            ));
        }
    }
    receipt.push_str("## Cited evidence\n\nPaths are relative to this run stage.\n\n| Evidence | Path | SHA-256 |\n|---|---|---|\n");
    receipt.push_str(&cited_rows(stage, &facts.cited)?);
    receipt.push_str("\n## Raw result index\n\n");
    receipt.push_str(&format!("Preparation CPU affinity: `{}`. Held-lock observations are recorded in each session journal and must equal this set.\n\n",facts.affinity));
    for ([owner, protocol, behavior, executable], response) in facts.owners.iter().zip(responses) {
        receipt.push_str(&format!(
            "Owner `{owner}` uses protocol `{protocol}` and behavior `{behavior}`; executable `{executable}`.\n\n"
        ));
        if let OwnerResponse::EmitOwner { rng: Some(rng), .. } = response {
            receipt.push_str(&format!(
                "Owner `{owner}` draws its fixtures from `{}`, version `{}`.\n\n",
                rng.implementation, rng.version
            ));
        }
    }
    let counts = &facts.counts;
    receipt.push_str(&format!("Accepted accounting: {} cells, {} probes, {} timed children, {} accepted results, {} raw windows, {} timing progress records. Observed {} attempts, {} orchestration actions, {} sessions at the receipt projection journal_sequence. Later finalization and resume events remain in the authoritative journal.\n\n",counts.cells,counts.probes,counts.timed_children,counts.accepted_results,counts.windows,counts.progress_records,facts.attempts,facts.orchestration,facts.sessions));
    receipt.push_str(&format!(
        "The run file `{}/{RAW_RESULT_INDEX}` lists every accepted raw key with its field, stratum, candidate and task; SHA-256 `{}`.\n",
        ".",
        Sha256Digest::of(index).as_str()
    ));
    receipt.push_str(&format!(
        "The run file `{}/{OWNER_DECISIONS}` holds the complete owner decisions, every raw timing window included; SHA-256 `{}`. The decisions above replace each raw `samples` array with its `sample_count`.\n",
        ".",
        Sha256Digest::of(decisions).as_str()
    ));
    Ok(receipt)
}
fn candidate_directory(
    stage: &Path,
    process: &str,
    log: &ExecutionLog,
) -> io::Result<std::path::PathBuf> {
    let root = stage.join("candidates");
    fs::create_dir_all(&root)?;
    File::open(stage)?.sync_all()?;
    let path = root.join(format!(
        "{process}-{}-{}",
        log.session_id(),
        log.next_sequence()
    ));
    fs::create_dir(&path)?;
    File::open(&root)?.sync_all()?;
    Ok(path)
}
fn promote(source: &ArtifactIdentity, target: &Path) -> io::Result<ArtifactIdentity> {
    if artifact(&source.path)? != *source {
        return Err(invalid("candidate changed before promotion"));
    }
    let bytes = fs::read(&source.path)?;
    publish_artifact(artifact_stage(target)?, target, &bytes)?;
    let result = artifact(target)?;
    if result.sha256 != source.sha256 {
        return Err(invalid("promotion changed candidate bytes"));
    }
    Ok(result)
}
fn emit(
    config: &CampaignConfig,
    manifests: &[OwnerManifest],
    bundles: &[AcceptedResultsBundle],
    log: &mut ExecutionLog,
    start: Instant,
) -> io::Result<SessionOutcome> {
    let stage = &config.channels.stage;
    let declaration =
        CampaignDeclaration::for_campaign(Path::new("."), config.campaign_id.as_str())?;
    let mut responses = Vec::new();
    for (i, owner) in declaration.measured_owners.iter().enumerate() {
        let name = owner.name.as_str();
        let envelope = owner.name.envelope();
        if !may_launch_child(ns(start)) {
            return Ok(SessionOutcome::BudgetExhausted);
        }
        bundles[i].validate(&manifests[i], true)?;
        let input = save(&stage.join(format!("{name}-accepted.json")), &bundles[i])?;
        let producer = process(config, &format!("{name}-producer"))?;
        let response_path = stage.join(format!("{name}-owner-response.json"));
        let response = if response_path.exists() {
            read_json(&response_path)?
        } else {
            let directory = candidate_directory(stage, producer.id.as_str(), log)?;
            let timestamp = utc()?;
            let measurement = ObservedProvenance {
                identity: config.identity.clone(),
                process: producer.id.clone(),
                observed_utc: timestamp.clone(),
                runtime: config.runtime.clone(),
            };
            let assembly = ObservedProvenance {
                identity: config.identity.clone(),
                process: producer.id.clone(),
                observed_utc: timestamp,
                runtime: CanonicalJson::from_serializable(&AssemblyRuntime {
                    source_dirty: config.runtime.decode::<MeasurementRuntime>()?.source_dirty,
                    tool: format!(
                        "experiments/tuning-calibration/benches/{}.rs",
                        owner.name.crate_name().trim_start_matches("gf2-")
                    ),
                    tool_sha256: producer.executable_sha256.as_str().into(),
                })?,
            };
            let request = OwnerOperation::EmitOwner {
                request: Box::new(EmitOwnerRequest {
                    campaign_id: config.campaign_id.clone(),
                    manifest_sha256: manifests[i].manifest_sha256.clone(),
                    accepted_results: input,
                    measurement,
                    assembly,
                    output: directory.join("output.json"),
                }),
            };
            let request_artifact = save(&directory.join("request.json"), &request)?;
            log.append(
                JournalEvent::OwnerWrite,
                None,
                json!({"owner":manifests[i].owner,"request":request_artifact}),
            )?;
            let response = operation(&producer, &request, Some(log))?;
            let OwnerResponse::EmitOwner {
                artifact: output,
                rng,
                ..
            } = &response
            else {
                return Err(invalid("owner emitted wrong response"));
            };
            if rng.as_ref() != config.fixture_generators.get(name) {
                return Err(invalid(
                    "owner emission and campaign record state different fixture generators",
                ));
            }
            if artifact(&directory.join("output.json"))? != *output {
                return Err(invalid("owner candidate path/digest differs from request"));
            }
            File::open(&output.path)?.sync_all()?;
            File::open(&directory)?.sync_all()?;
            save(&directory.join("response.json"), &response)?;
            save(&response_path, &response)?;
            response
        };
        let OwnerResponse::EmitOwner {
            artifact: owner,
            decisions,
            ..
        } = &response
        else {
            return Err(invalid("owner emission returned wrong operation"));
        };
        let canonical = promote(owner, &stage.join(&envelope))?;
        log.append(JournalEvent::OwnerReopen,None,json!({"owner":manifests[i].owner,"candidate":owner,"artifact":canonical,"decisions":decisions}))?;
        responses.push(response);
    }
    if !may_launch_child(ns(start)) {
        return Ok(SessionOutcome::BudgetExhausted);
    }
    compose_complete(
        stage,
        &config.campaign_id,
        RecordedSource::of(&config.identity.source_revision, &config.runtime)?,
        &process(config, "composer")?,
        &declaration,
        log,
    )?;
    make_receipt(config, &declaration, bundles, &responses)?;
    if ns(start) > SESSION_BUDGET_SECONDS * 1_000_000_000 {
        return Ok(SessionOutcome::BudgetExhausted);
    }
    Ok(SessionOutcome::Complete)
}
/// Composes every declared owner's staged envelope, in composition order,
/// into the complete envelope and promotes it to `complete.json`. A recorded
/// candidate is promoted without another composer run.
fn compose_complete(
    stage: &Path,
    campaign_id: &Token,
    source: RecordedSource,
    composer: &ProcessDescriptor,
    declaration: &CampaignDeclaration,
    log: &mut ExecutionLog,
) -> io::Result<()> {
    let inputs = declaration
        .owners()
        .into_iter()
        .map(|owner| Ok((owner, artifact(&stage.join(owner.envelope()))?)))
        .collect::<io::Result<Vec<_>>>()?;
    let with_inputs = |mut record: Value| -> io::Result<Value> {
        for (owner, input) in &inputs {
            record[owner.as_str()] = serde_json::to_value(input).map_err(invalid)?;
        }
        Ok(record)
    };
    let output = stage.join("complete.json");
    let candidate_record = stage.join("composition-candidate.json");
    let composition: Value = if candidate_record.exists() {
        read_json(&candidate_record)?
    } else {
        let directory = candidate_directory(stage, "composer", log)?;
        let candidate = directory.join("output.json");
        let mut args = vec!["complete".to_owned()];
        args.extend(
            inputs
                .iter()
                .map(|(_, input)| input.path.to_string_lossy().into_owned()),
        );
        args.extend([
            candidate.to_string_lossy().into_owned(),
            campaign_id.as_str().into(),
            utc()?,
            source.revision.to_owned(),
            source.dirty.to_string(),
            composer.executable_sha256.as_str().into(),
        ]);
        let request = save(
            &directory.join("request.json"),
            &with_inputs(
                json!({"schema":"tuning-campaign-composition-request-v1","process":composer,"args":args}),
            )?,
        )?;
        log.append(
            JournalEvent::Composition,
            None,
            json!({"request":request,"args":args,"process":composer}),
        )?;
        record_budget(log, "before-launch", composer.id.as_str(), None)?;
        log.append(
            JournalEvent::OrchestrationStart,
            None,
            json!({"kind":"orchestration-start","process":"composer","request":request}),
        )?;
        let result = run_process(
            composer.command(&args)?,
            b"",
            Duration::from_secs(CHILD_TIMEOUT_SECONDS),
            Duration::from_secs(CHILD_KILL_GRACE_SECONDS),
            |_| Ok(()),
            |_| Ok(()),
        )?;
        let exit = save(
            &directory.join("exit.json"),
            &json!({"outcome":result.outcome,"stdout":result.stdout,"stderr":result.stderr}),
        )?;
        log.append(JournalEvent::OrchestrationExit,None,json!({"kind":"orchestration-exit","process":"composer","exit":exit,"outcome":result.outcome}))?;
        record_budget(log, "after-result", composer.id.as_str(), None)?;
        if !result.outcome.accepts_result()? {
            return Err(invalid("composition failed"));
        }
        File::open(&candidate)?.sync_all()?;
        File::open(&directory)?.sync_all()?;
        let composition = with_inputs(
            json!({"schema":"tuning-campaign-composition-v1","args":args,"source_revision":source.revision,"source_dirty":source.dirty,"tool_sha256":composer.executable_sha256,"candidate":artifact(&candidate)?,"request":request,"exit":exit}),
        )?;
        save(&directory.join("response.json"), &composition)?;
        save(&candidate_record, &composition)?;
        composition
    };
    let candidate: ArtifactIdentity = serde_json::from_value(
        composition
            .get("candidate")
            .cloned()
            .ok_or_else(|| invalid("missing composition candidate"))?,
    )
    .map_err(invalid)?;
    let canonical = promote(&candidate, &output)?;
    let mut composition = composition;
    composition
        .as_object_mut()
        .ok_or_else(|| invalid("invalid composition record"))?
        .insert(
            "output".into(),
            serde_json::to_value(&canonical).map_err(invalid)?,
        );
    save(&stage.join("composition.json"), &composition)?;
    log.append(
        JournalEvent::CompositionReopen,
        None,
        json!({"candidate":candidate,"artifact":canonical}),
    )?;
    Ok(())
}
fn recover_unit(
    config: &CampaignConfig,
    unit: &LaunchUnit,
    log: &mut ExecutionLog,
    checkpoints: &mut CheckpointStore,
    records: &[tuning_campaign_support::journal::JournalRecord],
) -> io::Result<AcceptedResult> {
    let exit = records
        .iter()
        .rev()
        .find(|record| {
            record.event == JournalEvent::ChildExit
                && record.details.get("unit_key").and_then(Value::as_str) == Some(unit.key.as_str())
        })
        .ok_or_else(|| invalid("missing recoverable exit"))?;
    let attempt: Token = serde_json::from_value(
        exit.details
            .get("attempt")
            .cloned()
            .ok_or_else(|| invalid("exit attempt missing"))?,
    )
    .map_err(invalid)?;
    let streams = records
        .iter()
        .rev()
        .find(|record| {
            record.event == JournalEvent::RawStreams
                && record
                    .details
                    .pointer("/exit/attempt")
                    .and_then(Value::as_str)
                    == Some(attempt.as_str())
                && record.case == serde_json::to_value(&unit.identity).ok()
        })
        .ok_or_else(|| invalid("clean exit has no durable raw stream artifacts"))?;
    let stdout: ArtifactIdentity = serde_json::from_value(
        streams
            .details
            .get("stdout")
            .cloned()
            .ok_or_else(|| invalid("raw stdout missing"))?,
    )
    .map_err(invalid)?;
    let stderr: ArtifactIdentity = serde_json::from_value(
        streams
            .details
            .get("stderr")
            .cloned()
            .ok_or_else(|| invalid("raw stderr missing"))?,
    )
    .map_err(invalid)?;
    for stream in [&stdout, &stderr] {
        if !stream
            .path
            .starts_with(config.channels.stage.join("raw-attempts"))
            || artifact(&stream.path)? != *stream
        {
            return Err(invalid("raw recovered stream path/digest changed"));
        }
    }
    let mut recovered = ChildAttempt::recover_exited(
        log,
        unit.clone(),
        attempt,
        &fs::read(&stdout.path)?,
        stderr.sha256,
    )?;
    let result = recovered
        .result()
        .cloned()
        .ok_or_else(|| invalid("recovered attempt has no result"))?;
    if !recovered.is_validated() {
        let response = operation(
            &process(config, unit.process.as_str())?,
            &OwnerOperation::ValidateResult {
                unit: Box::new(unit.clone()),
                result: Box::new(result.clone()),
            },
            Some(log),
        )?;
        recovered.owner_validated(log, &response)?;
    }
    let accepted = accept_checkpoint(log, checkpoints, unit, &result)?;
    log.append(
        JournalEvent::CellComplete,
        Some(serde_json::to_value(&unit.identity).map_err(invalid)?),
        json!({"key":unit.key,"checkpoint_sha256":accepted.sha256,"recovered":true}),
    )?;
    Ok(AcceptedResult {
        unit: unit.clone(),
        result,
        checkpoint_sha256: Sha256Digest::new(accepted.sha256)?,
    })
}
fn restore_derived_projection(
    stage: &Path,
    original: &OwnerManifest,
    request: &DeriveManifestRequest,
    observed: &DerivedManifest,
) -> io::Result<OwnerManifest> {
    let saved: DerivedManifest = read_json(&stage.join("derived-manifest.json"))?;
    if *observed != saved {
        return Err(invalid("owner derivation changed on resume"));
    }
    let resolved = original.apply_derivation(request, observed)?;
    save(&stage.join("core-resolved-manifest.json"), &resolved)?;
    Ok(resolved)
}
fn work(
    config: &CampaignConfig,
    log: &mut ExecutionLog,
    start: Instant,
) -> io::Result<SessionOutcome> {
    let mut manifests = resolved_manifests(config)?;
    let mut checkpoints = CheckpointStore::resume(
        &config.channels.checkpoints,
        config.campaign_id.as_str(),
        config.identity.clone(),
    )?;
    acknowledge_pending_recovery(log, &mut checkpoints, &config.campaign_id)?;
    let mut bundles = reconcile_campaign_checkpoints(log, &checkpoints, &manifests)?;
    let recovery_records = ExecutionLog::validate_prefix(
        &log.validated_synced_prefix()?,
        config.campaign_id.as_str(),
    )?;
    let recovery_keys: std::collections::BTreeSet<_> = recovery_records
        .iter()
        .filter(|record| record.event == JournalEvent::ChildExit)
        .filter_map(|record| {
            record
                .details
                .get("unit_key")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();

    // Re-run derivation against the immutable inputs on resume before consuming
    // any derived opaque case; it must reproduce exactly the saved output.
    if config.channels.stage.join("derived-manifest.json").exists() {
        let request: DeriveManifestRequest =
            read_json(&config.channels.stage.join("derived-request.json"))?;
        if !may_launch_child(ns(start)) {
            return Ok(SessionOutcome::BudgetExhausted);
        }
        let OwnerResponse::DeriveManifest { manifest } = operation(
            &process(config, "core-producer")?,
            &OwnerOperation::DeriveManifest {
                request: request.clone(),
            },
            Some(log),
        )?
        else {
            return Err(invalid("invalid derived response"));
        };
        manifests[0] = restore_derived_projection(
            &config.channels.stage,
            &config.manifests[0],
            &request,
            &manifest,
        )?;
        bundles[0].manifest_sha256 = manifests[0].manifest_sha256.clone();
    }
    for owner in 0..manifests.len() {
        let mut phase = None::<Token>;
        for index in 0..manifests[owner].ordered_units.len() {
            let unit = &manifests[owner].ordered_units[index];
            if unit.identity.phase.as_str() == "m4rm-joint"
                && !config.channels.stage.join("derived-manifest.json").exists()
            {
                if !may_launch_child(ns(start)) {
                    return Ok(SessionOutcome::BudgetExhausted);
                }
                manifests[owner] = derive(config, &config.manifests[owner], &bundles[owner], log)?;
                bundles[owner].manifest_sha256 = manifests[owner].manifest_sha256.clone();
            }
            let unit = &manifests[owner].ordered_units[index];
            if checkpoints.completed_unit(unit.key.as_str()).is_some() {
                continue;
            }
            if !may_launch_child(ns(start)) {
                return Ok(SessionOutcome::BudgetExhausted);
            }
            if phase.as_ref() != Some(&unit.identity.phase) {
                if let Some(old) = phase.take() {
                    log.append(JournalEvent::PhaseComplete, None, json!({"phase":old}))?;
                }
                phase = Some(unit.identity.phase.clone());
                log.append(
                    JournalEvent::PhaseStart,
                    None,
                    json!({"phase":phase,"owner":manifests[owner].owner}),
                )?;
            }
            let accepted = if recovery_keys.contains(unit.key.as_str()) {
                recover_unit(config, unit, log, &mut checkpoints, &recovery_records)?
            } else {
                bounded_unit(config, unit, log, &mut checkpoints)?
            };
            bundles[owner].accepted.push(accepted);
            if !may_launch_child(ns(start)) {
                return Ok(SessionOutcome::BudgetExhausted);
            }
        }
        if let Some(old) = phase.take() {
            log.append(JournalEvent::PhaseComplete, None, json!({"phase":old}))?;
        }
    }
    emit(config, &manifests, &bundles, log, start)
}
fn run_session(stage: &Path, session_id: &str) -> io::Result<SessionOutcome> {
    let start = Instant::now();
    let config: CampaignConfig = read_json(&stage.join("campaign.json"))?;
    let descriptor: SessionDescriptor = read_json(&stage.join("active-session.json"))?;
    if descriptor.session_id.as_str() != session_id {
        return Err(invalid("stale or mismatched session handoff"));
    }
    let mut store = SessionStore::reopen(descriptor.clone())?;
    store.consume_mode(SessionMode::RunSession)?;
    let mut log = store.repair_log()?;
    store.reconcile_journal(&mut log)?;
    let holder = inherited_lock(&descriptor.lock_path)?;
    store.transition(
        &mut log,
        SessionTransition::LockHeld {
            evidence: LockEvidence {
                lock_path: descriptor.lock_path,
                holder_pid: holder,
                observation: Token::new("inherited-fd-and-independent-flock-conflict")?,
            },
        },
    )?;
    SESSION_START
        .set(start)
        .map_err(|_| invalid("duplicate run mode in one process"))?;
    let result = match (|| {
        let observed = CpuAffinity::observe()?;
        log.append(JournalEvent::DriverDiagnostic,None,json!({"kind":"cpu-affinity","phase":"held-lock","observed":observed,"expected":config.affinity}))?;
        log.append(JournalEvent::DriverDiagnostic,None,json!({"kind":"host-observation","phase":"held-lock","observed":HostObservation::observe()?}))?;
        require_affinity(&config.affinity, &observed)?;
        verify_config(&config)?;
        work(&config, &mut log, start)
    })() {
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            Ok(SessionOutcome::BudgetExhausted)
        }
        other => other,
    };
    let outcome = match &result {
        Ok(outcome) => *outcome,
        Err(error) => {
            log.append(
                JournalEvent::DriverDiagnostic,
                None,
                json!({"driver_error":error.to_string()}),
            )?;
            SessionOutcome::Failed
        }
    };
    if !ALL_REAPED.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(invalid(
            "process cleanup not proven; finalizer must independently prove release",
        ));
    }
    store.transition(
        &mut log,
        SessionTransition::WorkFinished {
            evidence: WorkEvidence {
                outcome,
                all_descendants_reaped: true,
                active_elapsed_ns: ns(start),
            },
        },
    )?;
    result
}
fn session_records(
    log: &mut ExecutionLog,
    descriptor: &SessionDescriptor,
) -> io::Result<Vec<tuning_campaign_support::journal::JournalRecord>> {
    Ok(ExecutionLog::validate_prefix(
        &log.validated_synced_prefix()?,
        descriptor.campaign_id.as_str(),
    )?
    .into_iter()
    .filter(|r| r.session_id == descriptor.session_id.as_str())
    .collect())
}
fn proof(
    descriptor: &SessionDescriptor,
    log: &mut ExecutionLog,
) -> io::Result<IndependentReleaseEvidence> {
    let records = session_records(log, descriptor)?;
    let mut holder = None;
    let mut groups = Vec::new();
    for record in records {
        if record.event == JournalEvent::LockHold {
            if let Some(pid) = record
                .details
                .pointer("/session_transition/transition/evidence/holder_pid")
                .and_then(Value::as_u64)
            {
                holder = Some(pid as u32);
            }
        }
        if record.event == JournalEvent::ChildSpawn {
            if let Some(pid) = record.details.get("pid").and_then(Value::as_u64) {
                groups.push(pid as u32);
            }
        }
    }
    let holder = holder.ok_or_else(|| invalid("release proof lacks observed holder"))?;
    Ok(IndependentReleaseEvidence {
        holder_dead: !Path::new(&format!("/proc/{holder}")).exists(),
        descendants_dead: groups
            .into_iter()
            .map(live_group)
            .collect::<io::Result<Vec<_>>>()?
            .iter()
            .all(|live| !*live),
        lock_path: descriptor.lock_path.clone(),
        observed_utc: utc()?,
        lock_available: lock_available(&descriptor.lock_path)?,
    })
}
/// Regular files below `directory`, skipping entries named in `skip` at any
/// depth; a symlink is rejected.
fn stage_files(directory: &Path, skip: &[&str], files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if skip.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        if entry.file_type()?.is_symlink() {
            return Err(invalid("symlink in staged evidence"));
        }
        if path.is_dir() {
            stage_files(&path, skip, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
/// Files the final session checksum pins: everything except the journal,
/// the active claims, session control state and publication journals.
fn checksum_boundary(stage: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    stage_files(
        stage,
        &[
            "execution.log",
            "active-session.json",
            "active-preparation.json",
            "session-writer.lock",
            "sessions",
            "artifact-publications",
        ],
        &mut files,
    )?;
    Ok(files)
}
fn finish_checksum(store: SessionStore, log: &mut ExecutionLog) -> io::Result<()> {
    let stage = store.descriptor().channels.stage.clone();
    let artifacts = checksum_boundary(&stage)?
        .iter()
        .map(|path| artifact(path))
        .collect::<io::Result<Vec<_>>>()?;
    let identity = store.write_checksum(log, artifacts)?;
    store.retire(log, &identity)
}

fn observed_failure(records: &[tuning_campaign_support::journal::JournalRecord]) -> bool {
    records.iter().any(|record| {
        record.details.get("driver_error").is_some()
            || (record.event == JournalEvent::RawStreams
                && serde_json::from_value::<ChildCompletionEvidence>(record.details.clone())
                    .map_or(true, |evidence| {
                        !evidence.stream_validation.accepts_result()
                    }))
            || (record.event == JournalEvent::WorkFinished
                && record
                    .details
                    .pointer("/session_transition/transition/evidence/outcome")
                    .and_then(Value::as_str)
                    == Some("failed"))
            || (record.event == JournalEvent::ChildExit
                && record
                    .details
                    .get("outcome")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<ProcessOutcome>(v).ok())
                    .is_some_and(|outcome| !outcome.accepts_result().unwrap_or(false)))
    })
}
/// Copies fresh run records and profiles to an untracked output directory.
fn export_run(stage: &Path, output: &Path) -> io::Result<()> {
    let mut files = Vec::new();
    stage_files(
        stage,
        &["bin", "artifact-publications", "session-writer.lock"],
        &mut files,
    )?;
    for source in files {
        let destination = output.join(source.strip_prefix(stage).map_err(invalid)?);
        fs::create_dir_all(
            destination
                .parent()
                .ok_or_else(|| invalid("output has no parent"))?,
        )?;
        tuning_campaign_support::journal::atomic_replace(&destination, &fs::read(source)?)?;
    }
    println!("GF2_CAMPAIGN_OUTPUT={}", output.display());
    Ok(())
}

fn export_complete_run(config: &CampaignConfig) -> io::Result<()> {
    export_run(
        &config.channels.stage,
        Path::new("target/benchmarks/tuning_profiles")
            .join(config.campaign_id.as_str())
            .as_path(),
    )
}

fn finalize(stage: &Path, session_id: &str, exit_code: i32) -> io::Result<SessionOutcome> {
    let config: CampaignConfig = read_json(&stage.join("campaign.json"))?;
    let descriptor: SessionDescriptor = read_json(&stage.join("active-session.json"))?;
    if descriptor.session_id.as_str() != session_id {
        return Err(invalid("stale or mismatched session handoff"));
    }
    let mut store = SessionStore::reopen(descriptor.clone())?;
    store.consume_mode(SessionMode::FinalizeSession)?;
    let mut log = store.repair_log()?;
    store.reconcile_journal(&mut log)?;
    let before = store.lifecycle().state();
    let records = session_records(&mut log, &descriptor)?;
    let proposed = records
        .iter()
        .rev()
        .find_map(|record| {
            if record.event == JournalEvent::WorkFinished {
                record
                    .details
                    .pointer("/session_transition/transition/evidence/outcome")
                    .cloned()
            } else {
                None
            }
        })
        .map(serde_json::from_value::<SessionOutcome>)
        .transpose()
        .map_err(invalid)?
        .unwrap_or(SessionOutcome::Failed);
    store.transition(
        &mut log,
        SessionTransition::WrapperReturned {
            evidence: WrapperEvidence {
                exit_code: Some(exit_code),
                signal: None,
            },
        },
    )?;
    if before != SessionState::Prepared {
        let evidence = proof(&descriptor, &mut log)?;
        if !evidence.holder_dead || !evidence.descendants_dead || !evidence.lock_available {
            store.transition(&mut log, SessionTransition::ReleaseUnobserved)?;
            return Err(invalid(
                "lock release remains unobserved; active session retained",
            ));
        }
        store.transition(
            &mut log,
            SessionTransition::LockRelease {
                evidence: ReleaseEvidence::Independent { evidence },
            },
        )?;
    }
    if before == SessionState::LockHeld && !observed_failure(&records) {
        store.recover_transition(
            &mut log,
            SessionTransition::Interrupted {
                active_elapsed_censored: true,
            },
        )?;
        finish_checksum(store, &mut log)?;
        return Ok(SessionOutcome::Paused);
    }
    let outcome = if exit_code == 0 {
        proposed
    } else {
        SessionOutcome::Failed
    };
    let manifests = resolved_manifests(&config)?;
    let mut checkpoints = CheckpointStore::resume(
        &config.channels.checkpoints,
        config.campaign_id.as_str(),
        config.identity.clone(),
    )?;
    acknowledge_pending_recovery(&mut log, &mut checkpoints, &config.campaign_id)?;
    let bundles = reconcile_campaign_checkpoints(&mut log, &checkpoints, &manifests)?;
    if outcome == SessionOutcome::Complete {
        for (bundle, manifest) in bundles.iter().zip(&manifests) {
            bundle.validate(manifest, true)?;
        }
    }
    store.transition(&mut log, SessionTransition::Terminal { outcome })?;
    finish_checksum(store, &mut log)?;
    if outcome == SessionOutcome::Complete {
        export_complete_run(&config)?;
    }
    Ok(outcome)
}
fn writer_dead(writer: &ProcessIdentity) -> io::Result<bool> {
    writer.validate()?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    if boot.trim() != writer.boot_id.as_str() {
        return Ok(true);
    }
    let stat = match fs::read_to_string(format!("/proc/{}/stat", writer.pid)) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let (_, tail) = stat
        .rsplit_once(')')
        .ok_or_else(|| invalid("invalid process stat"))?;
    let ticks = tail
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| invalid("missing start ticks"))?
        .parse::<u64>()
        .map_err(invalid)?;
    Ok(ticks != writer.start_time_ticks)
}
fn recover(stage: &Path) -> io::Result<()> {
    let descriptor: SessionDescriptor = read_json(&stage.join("active-session.json"))?;
    let mut store = SessionStore::reopen(descriptor.clone())?;
    let mut log = store.repair_log()?;
    store.reconcile_journal(&mut log)?;
    let state = store.lifecycle().state();
    if matches!(state, SessionState::Terminal | SessionState::Interrupted) {
        return finish_checksum(store, &mut log);
    }
    if state == SessionState::Prepared {
        let writers = store
            .writer_identities()?
            .into_iter()
            .map(|writer| {
                Ok(WriterDeathEvidence {
                    writer_dead: writer_dead(&writer)?,
                    writer,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let evidence = PrelockInterruptionEvidence {
            writers,
            lock_path: descriptor.lock_path.clone(),
            lock_available: lock_available(&descriptor.lock_path)?,
            observed_utc: utc()?,
            active_elapsed_censored: true,
        };
        store.recover_transition(&mut log, SessionTransition::PrelockInterrupted { evidence })?;
        return finish_checksum(store, &mut log);
    }
    let evidence = proof(&descriptor, &mut log)?;
    if !evidence.holder_dead || !evidence.descendants_dead || !evidence.lock_available {
        if state != SessionState::ReleaseUnobserved {
            store.recover_transition(&mut log, SessionTransition::ReleaseUnobserved)?;
        }
        return Err(invalid(
            "prior process/lock remains live or release unobserved",
        ));
    }
    if state != SessionState::LockReleased {
        store.recover_transition(
            &mut log,
            SessionTransition::LockRelease {
                evidence: ReleaseEvidence::Independent { evidence },
            },
        )?;
    }
    if observed_failure(&session_records(&mut log, &descriptor)?) {
        store.recover_transition(
            &mut log,
            SessionTransition::Terminal {
                outcome: SessionOutcome::Failed,
            },
        )?;
    } else {
        store.recover_transition(
            &mut log,
            SessionTransition::Interrupted {
                active_elapsed_censored: true,
            },
        )?;
    }
    finish_checksum(store, &mut log)
}
fn discover_preparation(stage: &Path) -> io::Result<()> {
    let identity = PreparationStore::discover_pending(stage)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &identity).map_err(invalid)?;
    writeln!(output)?;
    output.flush()
}
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let [mode, stage] = args.as_slice() {
        if mode == "export-run" {
            let result = (|| {
                let config: CampaignConfig = read_json(&Path::new(stage).join("campaign.json"))?;
                let complete = campaign_complete(&config.channels, &config.campaign_id)?;
                if complete {
                    export_complete_run(&config)?;
                }
                Ok::<_, io::Error>(complete)
            })();
            match result {
                Ok(complete) => std::process::exit(if complete { 0 } else { 3 }),
                Err(error) => {
                    eprintln!("tuning-extent-campaign-driver: {error}");
                    std::process::exit(1);
                }
            }
        }
    }
    let result=match args.as_slice(){
        [mode,stage] if mode=="discover-preparation"=>discover_preparation(Path::new(stage)).map(|_|SessionOutcome::Paused),
        [mode,stage,campaign,session,lock,staging] if mode=="prepare-session"=>prepare(Path::new(stage),campaign,session,Path::new(lock),Some(Path::new(staging))).map(|_|SessionOutcome::Paused),
        [mode,stage,campaign,session,lock] if mode=="prepare-session"=>prepare(Path::new(stage),campaign,session,Path::new(lock),None).map(|_|SessionOutcome::Paused),
        [mode,stage,session] if mode=="run-session"=>run_session(Path::new(stage),session),
        [mode,stage,session,status] if mode=="finalize-session"=>status.parse::<i32>().map_err(invalid).and_then(|status|finalize(Path::new(stage),session,status)),
        _=>Err(invalid("usage: driver export-run STAGE | discover-preparation STAGE | prepare-session STAGE CAMPAIGN SESSION LOCK [STAGING_INPUT] | run-session STAGE SESSION | finalize-session STAGE SESSION WRAPPER_EXIT"))
    };
    match result {
        Ok(SessionOutcome::Failed) => std::process::exit(1),
        Ok(_) => {}
        Err(error) => {
            eprintln!("tuning-extent-campaign-driver: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuning_campaign_support::repository::repository_root;
    use tuning_campaign_support::scratch::{scratch, Scratch};

    /// The child timeout of a run whose child exits by itself: no deadline.
    const NO_DEADLINE: Duration = Duration::MAX;

    /// The committed declaration of the published extent campaign.
    fn extent_declaration() -> CampaignDeclaration {
        CampaignDeclaration::for_campaign(
            &repository_root().unwrap(),
            "gf2-a83583e0-19700101t000000z-1",
        )
        .unwrap()
    }
    /// The committed declaration of the seam calibration campaign.
    fn seam_declaration() -> CampaignDeclaration {
        CampaignDeclaration::for_campaign(
            &repository_root().unwrap(),
            "gf2-dbd8787d-19700101t000000z-1",
        )
        .unwrap()
    }

    #[test]
    fn staged_process_receives_only_the_declared_measurement_environment() {
        let executable = artifact(Path::new("/usr/bin/env")).unwrap();
        let process = ProcessDescriptor {
            id: Token::new("environment-probe").unwrap(),
            executable: executable.path,
            executable_sha256: executable.sha256,
            arguments: vec![],
            environment: measurement_environment(),
            working_directory: fs::canonicalize(".").unwrap(),
        };
        let output = process.command(&[]).unwrap().output().unwrap();
        assert!(output.status.success());
        let actual: BTreeMap<String, String> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                let (key, value) = line.split_once('=').unwrap();
                (key.to_owned(), value.to_owned())
            })
            .collect();
        assert!(
            actual == process.environment,
            "child inherited undeclared environment"
        );
    }

    #[test]
    fn staged_reporting_preflights_use_their_actual_cli_flags_and_empty_stdin() {
        use std::os::unix::fs::PermissionsExt;

        let stage = scratch("gf2-driver-report-cli");
        let executable = stage.join("owner");
        fs::write(
            &executable,
            b"#!/bin/sh\ninput=$(cat)\ntest -z \"$input\" || exit 8\ntest \"$#\" = 1 || exit 9\ncase \"$1\" in\n  --self-check) operation=self-check ;;\n  --list-grid) operation=list-grid ;;\n  --capability-report) operation=capability-report ;;\n  *) exit 10 ;;\nesac\nprintf 'GF2_TUNING_RESULT={\"operation\":\"%s\",\"evidence\":\"{}\"}' \"$operation\"\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let executable = artifact(&executable).unwrap();
        let process = ProcessDescriptor {
            id: Token::new("report-owner").unwrap(),
            executable: executable.path,
            executable_sha256: executable.sha256,
            arguments: vec!["--owner-operation".into()],
            environment: measurement_environment(),
            working_directory: fs::canonicalize(".").unwrap(),
        };
        for label in ["self-check", "list-grid", "capability-report"] {
            let response = report_cli(&process, label, None).unwrap();
            verify_report_response(label, &response).unwrap();
        }
        assert!(report_cli(&process, "unknown", None).is_err());

        let mut log = ExecutionLog::create_new(&stage, "campaign", "session").unwrap();
        log.append(JournalEvent::CampaignStart, None, json!({}))
            .unwrap();
        report_cli(&process, "self-check", Some(&mut log)).unwrap();
        let records =
            ExecutionLog::validate_prefix(&fs::read(log.path()).unwrap(), "campaign").unwrap();
        let start = records
            .iter()
            .find(|record| record.event == JournalEvent::OrchestrationStart)
            .unwrap();
        let exit = records
            .iter()
            .find(|record| record.event == JournalEvent::OrchestrationExit)
            .unwrap();
        assert_eq!(
            exit.details["start_sequence"].as_u64(),
            Some(start.sequence)
        );
    }

    #[test]
    fn incomplete_executable_staging_replays_before_campaign_config_exists() {
        let stage = scratch("gf2-driver-staging-replay");
        fs::create_dir(stage.join("build")).unwrap();
        let source_revision = command_text("git", &["rev-parse", "HEAD"]).unwrap();
        let source_tree = command_text("git", &["rev-parse", "HEAD^{tree}"]).unwrap();
        let before_path = stage.join("build/source-before.json");
        let after_path = stage.join("build/source-after.json");
        fs::write(
            &before_path,
            encoded(&BuildSourceObservation {
                schema: "tuning-campaign-build-source-v1".into(),
                phase: "before-build".into(),
                source_revision: source_revision.clone(),
                source_tree: source_tree.clone(),
                porcelain: String::new(),
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            &after_path,
            encoded(&BuildSourceObservation {
                schema: "tuning-campaign-build-source-v1".into(),
                phase: "after-build".into(),
                source_revision,
                source_tree,
                porcelain: String::new(),
            })
            .unwrap(),
        )
        .unwrap();
        let source = stage.join("built-driver");
        fs::write(&source, b"unchanged staged executable").unwrap();
        let source = artifact(&source).unwrap();
        let staging = StagingManifest {
            schema: "tuning-campaign-staging-v1".into(),
            source_before: artifact(&before_path).unwrap(),
            source_after: artifact(&after_path).unwrap(),
            executables: ["algebra-producer", "composer", "core-producer", "driver"]
                .into_iter()
                .map(|name| (Token::new(name).unwrap(), source.clone()))
                .collect(),
        };
        let input = stage.join("build-input.json");
        fs::write(&input, encoded(&staging).unwrap()).unwrap();
        fs::create_dir(stage.join("bin")).unwrap();
        publish_artifact(
            &stage,
            &stage.join("bin/algebra-producer"),
            &fs::read(&source.path).unwrap(),
        )
        .unwrap();
        stage_executables(&stage, &input, &extent_declaration()).unwrap();
        assert!(!stage.join("campaign.json").exists());
        for name in staging.executables.keys() {
            assert_eq!(
                artifact(&stage.join("bin").join(name.as_str()))
                    .unwrap()
                    .sha256,
                source.sha256
            );
        }
        stage_executables(&stage, &input, &extent_declaration()).unwrap();
        assert!(
            stage_executables(&stage, &input, &seam_declaration()).is_err(),
            "the seam campaign stages no algebra producer"
        );
        fs::write(&source.path, b"changed producer").unwrap();
        assert!(stage_executables(&stage, &input, &extent_declaration()).is_err());
    }

    /// The producing-input manifest of [`recorded_checkout`], selecting
    /// `build_inputs` beside its one behavior source `input.rs`.
    fn write_producing_manifest(root: &Path, build_inputs: &[&str]) {
        fs::write(
            root.join("producing-inputs.json"),
            serde_json::to_vec(&json!({
                "schema": "tuning-campaign-producing-inputs-v1",
                "behavior_sources": ["input.rs"],
                "lifecycle_sources": ["input.rs"],
                "build_inputs": build_inputs,
            }))
            .unwrap(),
        )
        .unwrap();
    }
    /// A scratch git checkout with one committed behavior source, one other
    /// build input and their manifest, and the behavior and lifecycle digests
    /// a campaign records for them.
    fn recorded_checkout(name: &str) -> (Scratch, BTreeMap<String, String>, String) {
        let root = scratch(name);
        fs::write(root.join("input.rs"), b"frozen input").unwrap();
        fs::write(root.join("support.rs"), b"test support").unwrap();
        fs::write(root.join("other.rs"), b"outside the closure").unwrap();
        write_producing_manifest(&root, &["input.rs", "producing-inputs.json", "support.rs"]);
        for arguments in [
            &["init", "--quiet"][..],
            &["add", "--all"],
            &[
                "-c",
                "user.name=driver",
                "-c",
                "user.email=driver@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "recorded checkout",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&*root)
                .args(arguments)
                .status()
                .unwrap()
                .success());
        }
        let snapshot = ProducingInputs::capture(&root, "producing-inputs.json").unwrap();
        let lifecycle = snapshot.lifecycle_sha256().unwrap();
        (root, snapshot.behavior_sha256, lifecycle)
    }

    #[test]
    fn a_dirty_checkout_with_matching_input_digests_resumes() {
        let (root, behavior, lifecycle) = recorded_checkout("gf2-driver-dirty-resume");
        fs::write(root.join("other.rs"), b"edited outside the closure").unwrap();
        fs::write(root.join("untracked.rs"), b"untracked").unwrap();
        let porcelain = Command::new("git")
            .arg("-C")
            .arg(&*root)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(!porcelain.stdout.is_empty(), "the checkout is dirty");
        let holds = || {
            require_behavior_sources(&root, "producing-inputs.json", &behavior, &lifecycle).is_ok()
        };
        assert!(holds());
        let tree = || {
            command_text(
                "git",
                &["-C", root.to_str().unwrap(), "rev-parse", "HEAD^{tree}"],
            )
        };
        let recorded = tree().unwrap();
        for arguments in [
            &["add", "--all"][..],
            &[
                "-c",
                "user.name=driver",
                "-c",
                "user.email=driver@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "moved tree",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&*root)
                .args(arguments)
                .status()
                .unwrap()
                .success());
        }
        assert_ne!(tree().unwrap(), recorded, "the tree moved");
        assert!(holds());
    }

    #[test]
    fn an_edited_build_input_outside_the_behavior_sources_resumes() {
        let (root, behavior, lifecycle) = recorded_checkout("gf2-driver-edited-build-input");
        fs::write(root.join("support.rs"), b"edited test support").unwrap();
        write_producing_manifest(
            &root,
            &[
                "input.rs",
                "other.rs",
                "producing-inputs.json",
                "support.rs",
            ],
        );
        require_behavior_sources(&root, "producing-inputs.json", &behavior, &lifecycle).unwrap();
    }

    #[test]
    fn a_changed_behavior_source_refuses_the_resume_by_name() {
        let (root, behavior, lifecycle) = recorded_checkout("gf2-driver-changed-input");
        fs::write(root.join("input.rs"), b"changed input").unwrap();
        let refusal =
            require_behavior_sources(&root, "producing-inputs.json", &behavior, &lifecycle)
                .unwrap_err()
                .to_string();
        let observed = Sha256Digest::of(b"changed input");
        assert!(
            refusal.contains("input.rs")
                && refusal.contains(&behavior["input.rs"])
                && refusal.contains(observed.as_str()),
            "{refusal}"
        );
    }

    #[test]
    fn a_changed_staged_executable_refuses_the_resume_by_name() {
        let stage = scratch("gf2-driver-changed-executable");
        let path = stage.join("producer");
        fs::write(&path, b"staged producer").unwrap();
        let staged = artifact(&path).unwrap();
        let process = ProcessDescriptor {
            id: Token::new("producer").unwrap(),
            executable: staged.path.clone(),
            executable_sha256: staged.sha256.clone(),
            arguments: vec![],
            environment: measurement_environment(),
            working_directory: fs::canonicalize(".").unwrap(),
        };
        process.verify_staged().unwrap();
        fs::write(&path, b"rebuilt producer").unwrap();
        let refusal = process.verify_staged().unwrap_err().to_string();
        assert!(
            refusal.contains(staged.path.to_str().unwrap())
                && refusal.contains(staged.sha256.as_str())
                && refusal.contains(Sha256Digest::of(b"rebuilt producer").as_str()),
            "{refusal}"
        );
    }

    #[test]
    fn a_capability_report_must_name_its_fixture_generator() {
        let report = |rng: Value| CanonicalJson::from_serializable(&json!({"rng": rng})).unwrap();
        assert_eq!(
            stated_generator(&report(
                json!({"implementation": "x::Rng", "version": "x 1.0.0"})
            ))
            .unwrap(),
            FixtureGenerator {
                implementation: "x::Rng".into(),
                version: "x 1.0.0".into(),
            }
        );
        assert!(stated_generator(&CanonicalJson::new("{}").unwrap()).is_err());
        assert!(stated_generator(&report(json!({"implementation": "x::Rng"}))).is_err());
    }

    #[test]
    fn a_resume_compares_the_host_and_not_the_checkout_status() {
        let runtime = |source_dirty, toolchain: &str| MeasurementRuntime {
            source_dirty,
            toolchain: toolchain.into(),
            cpu_model: "cpu".into(),
            cpu_features: vec!["avx2".into()],
            os_kernel: "kernel".into(),
            governor: "{}".into(),
            receipt: "receipt.md".into(),
        };
        let recorded = runtime(false, "rustc 1.95.0");
        assert!(same_host(runtime(true, "rustc 1.95.0"), &recorded));
        assert!(!same_host(runtime(false, "rustc 1.96.0"), &recorded));
        let cited = CanonicalJson::from_serializable(&runtime(true, "rustc 1.95.0")).unwrap();
        assert!(RecordedSource::of("0", &cited).unwrap().dirty);
    }

    #[test]
    fn a_preparation_retry_matches_by_its_executable_and_behavior_digests() {
        let identity = |name: &str| ArtifactIdentity {
            path: PathBuf::from("/repository").join(name),
            sha256: Sha256Digest::of(name.as_bytes()),
        };
        let digests = |path: &str, bytes: &[u8]| -> BTreeMap<String, String> {
            [(path.to_owned(), Sha256Digest::of(bytes).as_str().into())].into()
        };
        let producer = artifact(Path::new("/usr/bin/env")).unwrap();
        let inputs =
            |revision: &str, source_dirty, behavior: &[u8], support: &[u8], executable: &[u8]| {
                BootstrapInputs {
                    revision: revision.repeat(40),
                    tree: revision.repeat(40),
                    behavior: digests("behavior.rs", behavior),
                    receipt: "receipt.md".into(),
                    runtime: CanonicalJson::from_serializable(&MeasurementRuntime {
                        source_dirty,
                        toolchain: "rustc 1.95.0".into(),
                        cpu_model: "cpu".into(),
                        cpu_features: vec!["avx2".into()],
                        os_kernel: "kernel".into(),
                        governor: "{}".into(),
                        receipt: "receipt.md".into(),
                    })
                    .unwrap(),
                    processes: vec![ProcessDescriptor {
                        id: Token::new("producer").unwrap(),
                        executable: producer.path.clone(),
                        executable_sha256: Sha256Digest::of(executable),
                        arguments: vec![],
                        environment: measurement_environment(),
                        working_directory: PathBuf::from("/repository"),
                    }],
                    protocol: identity("protocol"),

                    affinity: CpuAffinity::observe().unwrap(),
                    staging: identity("staging"),
                    producing_manifest: identity(revision),
                    build_inputs: digests("support.rs", support),
                    host_admission_policy: HostAdmissionPolicy::declared(),
                }
            };
        let frozen = |revision, source_dirty, support: &[u8]| {
            inputs(revision, source_dirty, b"frozen", support, b"producer")
        };
        let recorded = frozen("a", false, b"support");
        let encoded = |inputs: BootstrapInputs| CanonicalJson::from_serializable(&inputs).unwrap();
        let intent = encoded(frozen("a", false, b"support"));
        assert_eq!(
            encoded(
                frozen("b", true, b"edited support")
                    .retrying(&recorded)
                    .unwrap()
            ),
            intent
        );
        for (changed, name) in [
            (
                inputs("a", false, b"changed", b"support", b"producer"),
                "behavior source behavior.rs",
            ),
            (
                inputs("a", false, b"frozen", b"support", b"rebuilt"),
                "staged executable producer",
            ),
        ] {
            let refusal = changed.retrying(&recorded).err().unwrap().to_string();
            assert!(refusal.contains(name), "{refusal}");
        }
    }

    #[test]
    fn a_build_source_observation_of_a_dirty_checkout_is_accepted() {
        let stage = scratch("gf2-driver-dirty-build-source");
        fs::create_dir(stage.join("build")).unwrap();
        let mut observations = Vec::new();
        for (phase, revision) in [("before", "a"), ("after", "b")] {
            let path = stage.join(format!("build/source-{phase}.json"));
            fs::write(
                &path,
                encoded(&BuildSourceObservation {
                    schema: "tuning-campaign-build-source-v1".into(),
                    phase: format!("{phase}-build"),
                    source_revision: revision.repeat(40),
                    source_tree: revision.repeat(40),
                    porcelain: " M crates/gf2-core/src/lib.rs\n".into(),
                })
                .unwrap(),
            )
            .unwrap();
            observations.push(artifact(&path).unwrap());
        }
        let staging = StagingManifest {
            schema: "tuning-campaign-staging-v1".into(),
            source_before: observations[0].clone(),
            source_after: observations[1].clone(),
            executables: BTreeMap::new(),
        };
        validate_build_source_observations(&stage, &staging).unwrap();
    }

    #[test]
    fn relocated_build_source_observation_is_rejected_before_campaign_work() {
        let stage = scratch("gf2-driver-relocated-build-source");
        fs::create_dir(stage.join("build")).unwrap();
        let relocated = stage.join("source-before.json");
        fs::write(&relocated, b"{}").unwrap();
        let expected_after = stage.join("build/source-after.json");
        fs::write(&expected_after, b"{}").unwrap();
        let staging = StagingManifest {
            schema: "tuning-campaign-staging-v1".into(),
            source_before: artifact(&relocated).unwrap(),
            source_after: artifact(&expected_after).unwrap(),
            executables: BTreeMap::new(),
        };

        assert!(validate_build_source_observations(&stage, &staging).is_err());
        assert!(!stage.join("execution.log").exists());
        assert!(!stage.join("active-session.json").exists());
    }

    #[test]
    fn relocated_preflight_report_is_rejected_before_campaign_work() {
        let stage = scratch("gf2-driver-relocated-preflight");
        let mut reports = BTreeMap::new();
        for owner in ["core", "algebra"] {
            for mode in ["self-check", "list-grid", "capability-report"] {
                let name = format!("{owner}-{mode}");
                let path = stage.join(format!("{name}.json"));
                fs::write(&path, b"{}").unwrap();
                reports.insert(name, artifact(&path).unwrap());
            }
        }
        let relocated = stage.join("relocated-core-list-grid.json");
        fs::write(&relocated, b"{}").unwrap();
        reports.insert("core-list-grid".into(), artifact(&relocated).unwrap());

        assert!(validate_preflight_identities(&stage, &reports, &extent_declaration()).is_err());
        assert!(!stage.join("execution.log").exists());
        assert!(!stage.join("active-session.json").exists());
    }
    #[test]
    fn affinity_is_observed_from_the_current_os_mask_and_binds_resume() {
        let affinity = CpuAffinity::observe().unwrap();
        assert!(!affinity.cpus().is_empty());
        let cpu = affinity.cpus()[0];
        let output=Command::new("taskset").args(["-c",&cpu.to_string(),"python3","-c","print(next(x.split(':',1)[1].strip() for x in open('/proc/self/status') if x.startswith('Cpus_allowed_list:')))"]).output().unwrap();
        assert!(output.status.success());
        let restricted =
            CpuAffinity::parse(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
        assert_eq!(restricted.cpus(), &[cpu]);
        assert!(CpuAffinity::parse("2-1").is_err());
        assert!(CpuAffinity::parse("").is_err());
        let changed = CpuAffinity::try_from(vec![cpu + 1]).unwrap();
        assert!(require_affinity(&restricted, &changed).is_err());
    }
    fn probe_fixture(
        stderr: &[u8],
    ) -> (
        Scratch,
        CampaignConfig,
        LaunchUnit,
        ChildResult,
        ExecutionLog,
        CheckpointStore,
    ) {
        use std::os::unix::fs::PermissionsExt;
        let stage = scratch("gf2-driver-probe-checkpoint");
        let channels = SessionChannels::for_stage(&stage).unwrap();
        let campaign = Token::new("driver-probe-test").unwrap();
        let unit = LaunchUnit::new(
            0,
            UnitIdentity {
                protocol: Token::new("mock-protocol").unwrap(),
                owner: Token::new("mock-owner").unwrap(),
                campaign_id: campaign.clone(),
                phase: Token::new("mock-phase").unwrap(),
                field: Token::new("mock-field").unwrap(),
                stratum: Token::new("mock-stratum").unwrap(),
                candidate: Token::new("mock-candidate").unwrap(),
                task: Task::Probe,
            },
            Token::new("core-producer").unwrap(),
            CanonicalJson::new("{}".to_owned()).unwrap(),
        )
        .unwrap();
        let expected = ChildResult {
            schema: RESULT_SCHEMA.into(),
            identity: unit.identity.clone(),
            case_sha256: unit.case.digest(),
            outcome: ChildOutcome::Complete,
            samples: vec![],
            payload: CanonicalJson::new("{}").unwrap(),
        };
        let response = OwnerResponse::ValidateResult {
            unit_key: unit.key.clone(),
            result_sha256: expected.digest().unwrap(),
        };
        let child_line = transport::encode_result_line(&expected).unwrap();
        let owner_line = transport::encode_result_line(&response).unwrap();
        let script = stage.join("mock-owner");
        fs::write(&script,format!("#!/usr/bin/env python3\nimport sys\nsys.stdin.buffer.read()\nprint({} if sys.argv[1]=='--owner-operation' else {})\nif sys.argv[1]!='--owner-operation': sys.stderr.buffer.write(bytes({}))\n",serde_json::to_string(&owner_line).unwrap(),serde_json::to_string(&child_line).unwrap(),serde_json::to_string(stderr).unwrap())).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let executable = artifact(&script).unwrap();
        let descriptor = ProcessDescriptor {
            id: Token::new("core-producer").unwrap(),
            executable: executable.path.clone(),
            executable_sha256: executable.sha256.clone(),
            arguments: vec!["--fresh-child".into()],
            environment: measurement_environment(),
            working_directory: stage.to_path_buf(),
        };
        let digest = Sha256Digest::of(b"test identity").as_str().to_owned();
        let identity = ResumeIdentity {
            protocol_digest: digest.clone(),
            source_revision: "a".repeat(40),
            source_sha256: digest.clone(),
            ordered_work_manifest_sha256: digest.clone(),
            process_descriptors_sha256: digest.clone(),
            executable_sha256: BTreeMap::from([(
                "core-producer".into(),
                executable.sha256.as_str().into(),
            )]),
            behavior_sha256: BTreeMap::from([("mock-owner".into(), digest.clone())]),
            lifecycle_schema: LIFECYCLE_SCHEMA.into(),
            lifecycle_behavior_sha256: digest,
            feature_contract: FEATURE_CONTRACT.into(),
            thread_contract: THREAD_CONTRACT.into(),
            host_identity: "test-host".into(),
        };
        let config = CampaignConfig {
            schema: "tuning-extent-campaign-v1".into(),
            campaign_id: campaign.clone(),
            channels: channels.clone(),
            identity: identity.clone(),
            manifests: vec![],
            processes: vec![descriptor],
            runtime: CanonicalJson::new("{}").unwrap(),
            protocol: executable.clone(),

            receipt: "test.md".into(),
            affinity: CpuAffinity::observe().unwrap(),
            source_tree: String::new(),
            producing_manifest: executable.clone(),
            build_inputs: BTreeMap::new(),
            preflight_reports: BTreeMap::new(),
            host_admission_policy: HostAdmissionPolicy::declared(),
            imported_owners: vec![],
            fixture_generators: BTreeMap::new(),
        };
        let mut log = ExecutionLog::create_new(&stage, campaign.as_str(), "first-session").unwrap();
        log.append(JournalEvent::CampaignStart, None, json!({}))
            .unwrap();
        let checkpoints =
            CheckpointStore::create_new(&channels.checkpoints, campaign.as_str(), identity)
                .unwrap();
        (stage, config, unit, expected, log, checkpoints)
    }
    #[test]
    fn interrupted_derived_projection_publication_is_replayed_and_bound() {
        let (_stage, config, unit, _result, _log, _checkpoints) = probe_fixture(b"");
        let stage = &config.channels.stage;
        let mut units = Vec::new();
        for (ordinal, task) in std::iter::once(Task::Probe)
            .chain((0..5).map(|execution| Task::Measure { execution }))
            .enumerate()
        {
            let mut identity = unit.identity.clone();
            identity.task = task;
            units.push(
                LaunchUnit::new(
                    ordinal as u64,
                    identity,
                    unit.process.clone(),
                    CanonicalJson::new("{}").unwrap(),
                )
                .unwrap(),
            );
        }
        let mut original = OwnerManifest {
            schema: MANIFEST_SCHEMA.into(),
            owner: unit.identity.owner.clone(),
            owner_protocol: unit.identity.protocol.clone(),
            behavior_token: Token::new("mock-behavior").unwrap(),
            campaign_id: config.campaign_id.clone(),
            phases: vec![unit.identity.phase.clone()],
            candidate_blocks: vec![CandidateBlock {
                phase: unit.identity.phase.clone(),
                field: unit.identity.field.clone(),
                stratum: unit.identity.stratum.clone(),
                base_candidates: vec![unit.identity.candidate.clone()],
            }],
            counts: DeclaredCounts::for_cells(1).unwrap(),
            processes: config.processes.clone(),
            ordered_units: units.clone(),
            manifest_sha256: Sha256Digest::of(b""),
        };
        original.seal().unwrap();
        let input = save(&stage.join("mock-input.json"), &json!({})).unwrap();
        let request = DeriveManifestRequest {
            campaign_id: config.campaign_id.clone(),
            original_manifest_sha256: original.manifest_sha256.clone(),
            reserved_units: units.clone(),
            accepted_inputs: input.clone(),
        };
        for unit in &mut units {
            unit.case = CanonicalJson::new("{\"derived\":true}").unwrap();
        }
        let observed = DerivedManifest {
            original_manifest_sha256: original.manifest_sha256.clone(),
            accepted_inputs_sha256: input.sha256,
            units,
            derivation: CanonicalJson::new("{}").unwrap(),
        };
        save(&stage.join("derived-manifest.json"), &observed).unwrap();
        let resolved = restore_derived_projection(stage, &original, &request, &observed).unwrap();
        assert_eq!(
            read_json::<OwnerManifest>(&stage.join("core-resolved-manifest.json")).unwrap(),
            resolved
        );
        assert_eq!(
            restore_derived_projection(stage, &original, &request, &observed).unwrap(),
            resolved
        );
        let mut changed = observed;
        changed.derivation = CanonicalJson::new("{\"changed\":true}").unwrap();
        assert!(restore_derived_projection(stage, &original, &request, &changed).is_err());
    }
    #[test]
    fn rejected_raw_streams_cannot_recover_after_completion_crash() {
        for stderr in [
            b"unterminated".as_slice(),
            b"\xff".as_slice(),
            b"GF2_TUNING_PROGRESS={}\n".as_slice(),
        ] {
            let (_stage, config, unit, _expected, mut log, mut checkpoints) = probe_fixture(stderr);
            assert!(bounded_unit_with_hook(
                &config,
                &unit,
                &mut log,
                &mut checkpoints,
                |boundary| if boundary == UnitBoundary::Completion {
                    Err(invalid("injected completion crash"))
                } else {
                    Ok(())
                }
            )
            .is_err());
            repair_child_exits(&mut log).unwrap();
            let records = ExecutionLog::validate_prefix(
                &log.validated_synced_prefix().unwrap(),
                config.campaign_id.as_str(),
            )
            .unwrap();
            assert!(recover_unit(&config, &unit, &mut log, &mut checkpoints, &records).is_err());
            assert!(checkpoints.completed_keys().is_empty());
        }
    }
    #[test]
    fn clean_completion_crashes_recover_without_fresh_child_replay() {
        for stop in [
            UnitBoundary::Completion,
            UnitBoundary::Exit,
            UnitBoundary::Validation,
        ] {
            let (_stage, config, unit, expected, mut log, mut checkpoints) = probe_fixture(b"");
            assert!(bounded_unit_with_hook(
                &config,
                &unit,
                &mut log,
                &mut checkpoints,
                |boundary| if boundary == stop {
                    Err(invalid("injected completion crash"))
                } else {
                    Ok(())
                }
            )
            .is_err());
            repair_child_exits(&mut log).unwrap();
            let records = ExecutionLog::validate_prefix(
                &log.validated_synced_prefix().unwrap(),
                config.campaign_id.as_str(),
            )
            .unwrap();
            let recovered =
                recover_unit(&config, &unit, &mut log, &mut checkpoints, &records).unwrap();
            assert_eq!(recovered.result, expected);
            let records = ExecutionLog::validate_prefix(
                &log.validated_synced_prefix().unwrap(),
                config.campaign_id.as_str(),
            )
            .unwrap();
            assert_eq!(
                records
                    .iter()
                    .filter(|r| r.event == JournalEvent::ChildSpawn)
                    .count(),
                1
            );
        }
    }
    #[test]
    fn a_probe_streams_validates_and_commits_one_bound_checkpoint() {
        let (_stage, config, unit, expected, mut log, mut checkpoints) = probe_fixture(b"");
        let campaign = config.campaign_id.clone();
        let accepted = bounded_unit(&config, &unit, &mut log, &mut checkpoints).unwrap();
        assert_eq!(accepted.result, expected);
        let (saved, bound): (LaunchUnit, BoundResult) =
            checkpoints.load(unit.key.as_str()).unwrap();
        assert_eq!(saved, unit);
        assert_eq!(bound.result, expected);
        let records = ExecutionLog::validate_prefix(
            &log.validated_synced_prefix().unwrap(),
            campaign.as_str(),
        )
        .unwrap();
        assert_eq!(
            records
                .iter()
                .filter(|r| r.event == JournalEvent::ChildSpawn)
                .count(),
            1
        );
        assert_eq!(
            records
                .iter()
                .filter(|r| r.event == JournalEvent::RawStreams)
                .count(),
            1
        );
        assert_eq!(
            records
                .iter()
                .filter(|r| r.event == JournalEvent::OrchestrationStart)
                .count(),
            1
        );
        assert!(records.iter().all(|r| !matches!(
            r.event,
            JournalEvent::ExecutionProgress | JournalEvent::WindowProgress
        )));
    }
    #[test]
    fn progress_is_delivered_before_exit() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            "import os,time; os.write(2,b'progress\\n'); time.sleep(.03); os.write(1,b'done')",
        ]);
        let mut order = Vec::new();
        let result = run_process(
            command,
            b"",
            NO_DEADLINE,
            Duration::from_millis(100),
            |_| Ok(()),
            |bytes| {
                order.push(bytes.to_vec());
                Ok(())
            },
        )
        .unwrap();
        order.push(result.stdout);
        assert_eq!(order, vec![b"progress\n".to_vec(), b"done".to_vec()]);
    }
    #[test]
    fn nonzero_exit_is_never_eligible() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf diagnostic >&2; exit 7"]);
        let result = run_process(
            command,
            b"",
            NO_DEADLINE,
            Duration::from_millis(100),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!result.outcome.accepts_result().unwrap());
        assert_eq!(result.stderr, b"diagnostic");
    }
    #[test]
    fn kill_grace_handles_a_child_ignoring_term() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            "import signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); time.sleep(20)",
        ]);
        let result = run_process(
            command,
            b"",
            Duration::from_millis(100),
            Duration::from_millis(30),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(matches!(
            result.outcome,
            ProcessOutcome::TimedOut {
                kill_grace_exhausted: true,
                all_descendants_reaped: true,
                ..
            }
        ));
    }
    #[test]
    fn timeout_reaps_an_escaped_descendant() {
        let mut command = Command::new("python3");
        command.args(["-c","import os,time; pid=os.fork();\nif pid==0: os.setsid(); time.sleep(20)\nelse: time.sleep(20)"]);
        let result = run_process(
            command,
            b"",
            Duration::from_millis(100),
            Duration::from_millis(30),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(matches!(
            result.outcome,
            ProcessOutcome::TimedOut {
                all_descendants_reaped: true,
                ..
            }
        ));
    }
    #[test]
    fn fresh_run_export_preserves_profiles_records_and_relative_layout() {
        let root = scratch("gf2-driver-export");
        let stage = root.join("stage");
        for (name, bytes) in [
            ("core-owner.json", "owner"),
            ("complete.json", "complete"),
            ("receipt.md", "receipt"),
            ("sessions/s1/retired.json", "retired"),
            ("bin/driver", "binary"),
        ] {
            let source = stage.join(name);
            fs::create_dir_all(source.parent().unwrap()).unwrap();
            fs::write(source, bytes).unwrap();
        }
        let output = root.join("output");
        export_run(&stage, &output).unwrap();
        export_run(&stage, &output).unwrap();
        for name in [
            "core-owner.json",
            "complete.json",
            "receipt.md",
            "sessions/s1/retired.json",
        ] {
            assert_eq!(
                fs::read(output.join(name)).unwrap(),
                fs::read(stage.join(name)).unwrap()
            );
        }
        assert!(!output.join("bin").exists());
    }

    #[test]
    fn promotion_is_idempotent_and_rejects_different_occupied_bytes() {
        let stage = scratch("gf2-driver-promotion");
        let source = stage.join("candidate.json");
        let target = stage.join("owner.json");
        fs::write(&source, b"canonical candidate").unwrap();
        let source = artifact(&source).unwrap();
        let first = promote(&source, &target).unwrap();
        assert_eq!(promote(&source, &target).unwrap(), first);
        fs::write(&target, b"different").unwrap();
        assert!(promote(&source, &target).is_err());
    }
    #[test]
    fn live_writer_and_reused_identity_are_distinguished() {
        let mut writer = ProcessIdentity::current().unwrap();
        assert!(!writer_dead(&writer).unwrap());
        writer.start_time_ticks += 1;
        assert!(writer_dead(&writer).unwrap());
    }
    #[test]
    fn held_lock_requires_an_inherited_descriptor() {
        let stage = scratch("gf2-driver-lock");
        let path = stage.join("host.lock");
        let lock = File::create(&path).unwrap();
        assert!(lock_available(&path).unwrap());
        lock.lock().unwrap();
        assert!(!lock_available(&path).unwrap());
        assert_eq!(inherited_lock(&path).unwrap(), std::process::id());
        lock.unlock().unwrap();
        assert!(inherited_lock(&path).is_err());
    }
    #[test]
    fn host_admission_policy_names_exactly_the_recorded_host_observation() {
        let recorded =
            serde_json::to_value(tuning_campaign_support::test_host::fixed_observation()).unwrap();
        let mut fields: Vec<String> = recorded.as_object().unwrap().keys().cloned().collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            HostAdmissionPolicy::declared().recorded_observations
        );
    }
    #[test]
    fn simultaneous_binary_streams_are_drained_without_loss() {
        let mut command = Command::new("python3");
        command.args(["-c", "import os,threading; t=threading.Thread(target=lambda: os.write(2,b'\\xff'*131072)); t.start(); os.write(1,b'x'*131072); t.join()"]);
        let mut stderr = Vec::new();
        let result = run_process(
            command,
            b"",
            NO_DEADLINE,
            Duration::from_millis(100),
            |_| Ok(()),
            |chunk| {
                stderr.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(result.stdout, vec![b'x'; 131072]);
        assert_eq!(stderr, vec![255; 131072]);
        assert!(result.outcome.accepts_result().unwrap());
    }

    #[test]
    fn campaign_stage_policy_rejects_non_tmp_and_mismatched_paths() {
        let declaration = seam_declaration();
        let campaign = format!("gf2-dbd8787d-20261001t000000z-{}", std::process::id());
        let expected = Path::new("/tmp").join(&campaign);
        assert!(validate_campaign_stage(&expected, &campaign, &declaration).is_ok());
        assert!(validate_campaign_stage(Path::new("/tmp/other"), &campaign, &declaration).is_err());
        assert!(
            validate_campaign_stage(&expected, "gf2-dbd8787d-20261001-000000-1", &declaration)
                .is_err()
        );
        assert!(validate_campaign_stage(
            Path::new("/srv/example/gf2-dbd8787d-20261001t000000z-1"),
            "gf2-dbd8787d-20261001t000000z-1",
            &declaration
        )
        .is_err());
        let uppercase = format!("gf2-dbd8787d-20261001T000000Z-{}", std::process::id());
        assert!(validate_campaign_stage(
            &Path::new("/tmp").join(&uppercase),
            &uppercase,
            &declaration
        )
        .is_err());
        let other = format!("gf2-a83583e0-20261001t000000z-{}", std::process::id());
        assert!(
            validate_campaign_stage(&Path::new("/tmp").join(&other), &other, &declaration).is_err(),
            "a run ID of another declaration's issue was accepted"
        );
    }

    #[test]
    fn campaign_stage_policy_accepts_the_launcher_minted_id() {
        let launcher = fs::read_to_string(
            repository_root()
                .unwrap()
                .join("dev/scripts/tuning-extent-campaign.sh"),
        )
        .unwrap();
        let format = launcher
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("campaign=gf2-$issue-$(date -u ")?
                    .strip_suffix(")-$$")
            })
            .expect("launcher mints its campaign ID from one date format");
        let stamp = Command::new("date").args(["-u", format]).output().unwrap();
        assert!(stamp.status.success());
        let declaration = seam_declaration();
        let campaign = format!(
            "{}{}-{}",
            declaration.prefix(),
            String::from_utf8(stamp.stdout).unwrap().trim_end(),
            std::process::id()
        );
        let stage = fs::canonicalize("/tmp").unwrap().join(&campaign);
        validate_campaign_stage(&stage, &campaign, &declaration).unwrap();
    }

    #[test]
    fn declarations_select_owners_counts_and_imports() {
        let root = repository_root().unwrap();
        let extent = extent_declaration();
        assert_eq!(extent.prefix(), "gf2-a83583e0-");
        assert_eq!(extent.total_cells(), 717);
        assert_eq!(
            extent.executables(),
            ["algebra-producer", "composer", "core-producer", "driver"]
        );
        assert!(extent.imported_owners.is_empty());
        let seam = seam_declaration();
        assert_eq!(seam.prefix(), "gf2-dbd8787d-");
        assert_eq!(seam.total_cells(), 756);
        assert_eq!(seam.executables(), ["composer", "core-producer", "driver"]);
        let imported = seam.imported("algebra").unwrap();
        section_wrapper(&imported.envelope.read(&root).unwrap(), &imported.section).unwrap();
        for (mutate, what) in [
            (
                (|d: &mut CampaignDeclaration| d.imported_owners.clear())
                    as fn(&mut CampaignDeclaration),
                "an uncovered owner",
            ),
            (|d| d.issue = "a83583e0".into(), "another issue"),
            (|d| d.measured_owners[0].cells = 0, "an empty owner"),
            (
                |d| d.protocol = "/abs/protocol.md".into(),
                "an absolute protocol",
            ),
            (
                |d| d.imported_owners[0].section = "gf2-core/selectors".into(),
                "a foreign imported section",
            ),
        ] {
            let mut changed = seam.clone();
            mutate(&mut changed);
            assert!(changed.validate("dbd8787d").is_err(), "accepted {what}");
        }
        let mut changed = imported.envelope.clone();
        changed.sha256 = Sha256Digest::of(b"other");
        assert!(changed.read(&root).is_err());
        for invalid_id in ["gf2-DBD8787D-1", "gf2-dbd8787-1", "dbd8787d-1"] {
            assert!(
                CampaignDeclaration::issue_of(invalid_id).is_err(),
                "{invalid_id}"
            );
        }
    }

    #[test]
    fn producing_input_manifest_rejects_authority_and_path_mutations() {
        let root = repository_root().unwrap();
        let recorded = |declaration: &CampaignDeclaration| -> ProducingInputs {
            serde_json::from_slice(&fs::read(root.join(&declaration.producing_manifest)).unwrap())
                .unwrap()
        };
        for declaration in [extent_declaration(), seam_declaration()] {
            // A finished campaign's manifest may name a file absent from
            // today's tree, so it is validated against a tree that holds
            // exactly the files it lists.
            let manifest = recorded(&declaration);
            let tree = scratch("gf2-driver-producing-inputs");
            for path in &manifest.build_inputs {
                let file = tree.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, b"").unwrap();
            }
            manifest.validate_at(&tree).unwrap();
            let mut changed = manifest.clone();
            changed.schema = "unknown".into();
            assert!(changed.validate_at(&tree).is_err());

            let mut changed = manifest.clone();
            changed.behavior_sources.swap(0, 1);
            assert!(changed.validate_at(&tree).is_err());

            let mut changed = manifest.clone();
            changed.lifecycle_sources.push("not/in/behavior.rs".into());
            changed.lifecycle_sources.sort();
            assert!(changed.validate_at(&tree).is_err());

            let mut changed = manifest.clone();
            changed.build_inputs.push("absent/from/tree.rs".into());
            changed.build_inputs.sort();
            assert!(changed.validate_at(&tree).is_err());

            let mut changed = manifest;
            changed.build_inputs[0] = "crates/*/Cargo.toml".into();
            changed.build_inputs.sort();
            assert!(changed.validate_at(&tree).is_err());
        }
        let seam = seam_declaration();
        let manifest = recorded(&seam);
        let lifecycle = ProducingInputs::hashes_at(&root, &manifest.lifecycle_sources).unwrap();
        assert!(seam.recorded_in(&lifecycle).is_ok());
    }

    #[test]
    fn timeout_kills_descendant_holding_pipes() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 20 & wait"]);
        let result = run_process(
            command,
            b"",
            Duration::from_millis(80),
            Duration::from_millis(100),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(matches!(result.outcome, ProcessOutcome::TimedOut { .. }));
        assert!(match result.outcome {
            ProcessOutcome::Exited {
                all_descendants_reaped,
                ..
            }
            | ProcessOutcome::Signaled {
                all_descendants_reaped,
                ..
            }
            | ProcessOutcome::TimedOut {
                all_descendants_reaped,
                ..
            } => all_descendants_reaped,
        });
    }

    #[test]
    fn stderr_callback_failure_still_drains_and_reaps() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf bad >&2; sleep 20"]);
        let result = run_process(
            command,
            b"",
            NO_DEADLINE,
            Duration::from_millis(100),
            |_| Ok(()),
            |_| Err(io::Error::other("bad progress")),
        )
        .unwrap();
        assert!(result.callback_error.is_some());
        assert!(match result.outcome {
            ProcessOutcome::Exited {
                all_descendants_reaped,
                ..
            }
            | ProcessOutcome::Signaled {
                all_descendants_reaped,
                ..
            }
            | ProcessOutcome::TimedOut {
                all_descendants_reaped,
                ..
            } => all_descendants_reaped,
        });
    }

    #[test]
    fn imported_owner_is_staged_reopened_and_journaled() {
        use std::os::unix::fs::PermissionsExt;
        let scratch_root = scratch("gf2-driver-import");
        let root = fs::canonicalize(scratch_root.path()).unwrap();
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        let declaration = seam_declaration();
        let imported = declaration.imported("algebra").unwrap().clone();
        let campaign = Token::new(format!("{}19700101t000000z-1", declaration.prefix())).unwrap();
        let reference = repository_root().unwrap().join(&imported.envelope.path);
        let composer_path = root.join("composer");
        fs::write(
            &composer_path,
            format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\nset -C\ncase \"$1\" in\n  core-owner) printf '{{}}' > \"$2\" ;;\n  complete) test \"$(sha256sum < \"$3\" | cut -d' ' -f1)\" = {algebra} || exit 5; test -e {root}/reject && exit 3; cat {reference} > \"$4\" ;;\n  *) exit 2 ;;\nesac\n",
                algebra = imported.envelope.sha256.as_str(),
                root = root.display(),
                reference = reference.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&composer_path, fs::Permissions::from_mode(0o755)).unwrap();
        let executable = artifact(&composer_path).unwrap();
        let composer = ProcessDescriptor {
            id: Token::new("composer").unwrap(),
            executable: executable.path,
            executable_sha256: executable.sha256,
            arguments: vec![],
            environment: measurement_environment(),
            working_directory: root.clone(),
        };
        let channels = SessionChannels::for_stage(&stage).unwrap();
        let mut log = ExecutionLog::create_new(&stage, campaign.as_str(), "session-1").unwrap();
        log.append(JournalEvent::CampaignStart, None, json!({}))
            .unwrap();
        let revision = "0".repeat(40);
        fs::write(root.join("reject"), b"").unwrap();
        let refused = import_owner(
            &repository_root().unwrap(),
            &channels,
            &campaign,
            RecordedSource {
                revision: &revision,
                dirty: true,
            },
            &composer,
            &imported,
            &mut log,
        )
        .unwrap_err();
        assert!(
            refused.to_string().contains("strict owner-only reopen"),
            "{refused}"
        );
        fs::remove_file(root.join("reject")).unwrap();
        let evidence = import_owner(
            &repository_root().unwrap(),
            &channels,
            &campaign,
            RecordedSource {
                revision: &revision,
                dirty: true,
            },
            &composer,
            &imported,
            &mut log,
        )
        .unwrap();
        assert_eq!(evidence.staged.path, stage.join("algebra-owner.json"));
        assert_eq!(evidence.staged.sha256, imported.envelope.sha256);
        assert_eq!(evidence.source, imported.envelope);
        let mut drifted = imported.clone();
        drifted.envelope.sha256 = Sha256Digest::of(b"other");
        assert!(import_owner(
            &repository_root().unwrap(),
            &channels,
            &campaign,
            RecordedSource {
                revision: &revision,
                dirty: false,
            },
            &composer,
            &drifted,
            &mut log,
        )
        .is_err());
    }

    /// The issue the coding fixture declaration names.
    const CODING_ISSUE: &str = "c0d1f1ed";

    /// A declaration that measures the coding owner and imports the core and
    /// algebra envelopes one committed campaign published.
    fn coding_declaration() -> CampaignDeclaration {
        let root = repository_root().unwrap();
        let algebra = seam_declaration().imported("algebra").unwrap().clone();
        let run = Path::new(&algebra.envelope.path)
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let core_path = format!("crates/gf2-core/data/tuning-profiles/{run}.json");
        let core = ImportedOwner {
            owner: Token::new(Owner::Core.crate_name()).unwrap(),
            name: Owner::Core,
            section: Owner::Core.section().to_owned(),
            envelope: RepositoryArtifact {
                sha256: Sha256Digest::of(&fs::read(root.join(&core_path)).unwrap()),
                path: core_path,
            },
        };
        let mut declaration = CampaignDeclaration {
            schema: DECLARATION_SCHEMA.into(),
            issue: CODING_ISSUE.into(),
            protocol: "protocol.md".into(),
            producing_manifest: "producing-build-inputs.json".into(),
            measured_owners: vec![MeasuredOwner {
                owner: Token::new(Owner::Coding.crate_name()).unwrap(),
                name: Owner::Coding,
                cells: 3,
            }],
            imported_owners: vec![core, algebra],
            sha256: None,
        };
        declaration.validate(CODING_ISSUE).unwrap();
        declaration.sha256 = Some(Sha256Digest::of(&encoded(&declaration).unwrap()));
        declaration
    }

    fn stand_in(path: &Path, script: &str) -> ProcessDescriptor {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        let executable = artifact(path).unwrap();
        ProcessDescriptor {
            id: Token::new("composer").unwrap(),
            working_directory: executable.path.parent().unwrap().to_owned(),
            executable: executable.path,
            executable_sha256: executable.sha256,
            arguments: vec![],
            environment: measurement_environment(),
        }
    }

    fn journaled(stage: &Path, campaign: &Token, kind: &str) -> usize {
        ExecutionLog::validate_prefix(
            &fs::read(stage.join("execution.log")).unwrap(),
            campaign.as_str(),
        )
        .unwrap()
        .iter()
        .filter(|record| record.details.get("kind").and_then(Value::as_str) == Some(kind))
        .count()
    }

    #[test]
    fn coding_declaration_measures_one_owner_and_imports_the_required_two() {
        let root = repository_root().unwrap();
        let coding = coding_declaration();
        assert_eq!(coding.prefix(), format!("gf2-{CODING_ISSUE}-"));
        assert_eq!(coding.total_cells(), 3);
        assert_eq!(
            coding.executables(),
            ["coding-producer", "composer", "driver"]
        );
        assert_eq!(
            coding.processes()[0],
            (
                "coding-producer".to_owned(),
                vec!["--fresh-child".to_owned()]
            )
        );
        let mut reopened: CampaignDeclaration =
            serde_json::from_slice(&encoded(&coding).unwrap()).unwrap();
        reopened.sha256 = coding.sha256.clone();
        assert_eq!(reopened, coding);
        for imported in &coding.imported_owners {
            section_wrapper(&imported.envelope.read(&root).unwrap(), &imported.section).unwrap();
        }
        for two_owner in [extent_declaration(), seam_declaration()] {
            assert!(!two_owner.owners().contains(&Owner::Coding));
        }
        let measured = |name: Owner| MeasuredOwner {
            owner: Token::new(name.crate_name()).unwrap(),
            name,
            cells: 1,
        };
        for (mutate, what) in [
            (
                (|d: &mut CampaignDeclaration, _: &dyn Fn(Owner) -> MeasuredOwner| {
                    d.imported_owners.pop();
                }) as fn(&mut CampaignDeclaration, &dyn Fn(Owner) -> MeasuredOwner),
                "an uncovered required owner",
            ),
            (
                |d, _| d.measured_owners.clear(),
                "a campaign that measures nothing",
            ),
            (
                |d, measured| {
                    d.imported_owners.remove(0);
                    d.measured_owners.push(measured(Owner::Core));
                },
                "measured owners out of composition order",
            ),
            (
                |d, measured| d.measured_owners.insert(0, measured(Owner::Core)),
                "an owner both measured and imported",
            ),
            (
                |d, _| d.measured_owners[0].owner = Token::new("gf2-core").unwrap(),
                "a name under another crate",
            ),
            (
                |d, _| d.imported_owners[0].section = Owner::Coding.section().to_owned(),
                "a foreign imported section",
            ),
        ] {
            let mut changed = coding.clone();
            mutate(&mut changed, &measured);
            assert!(changed.validate(CODING_ISSUE).is_err(), "accepted {what}");
        }
        assert!(
            serde_json::from_str::<MeasuredOwner>(
                "{\"owner\":\"gf2-sim\",\"name\":\"sim\",\"cells\":1}"
            )
            .is_err(),
            "accepted an owner outside the closed set"
        );
    }

    #[test]
    fn coding_campaign_stages_its_producer_and_no_imported_owner_producer() {
        let stage = scratch("gf2-driver-coding-staging");
        fs::create_dir(stage.join("build")).unwrap();
        let mut observations = Vec::new();
        for phase in ["before", "after"] {
            let path = stage.join(format!("build/source-{phase}.json"));
            fs::write(
                &path,
                encoded(&BuildSourceObservation {
                    schema: "tuning-campaign-build-source-v1".into(),
                    phase: format!("{phase}-build"),
                    source_revision: command_text("git", &["rev-parse", "HEAD"]).unwrap(),
                    source_tree: command_text("git", &["rev-parse", "HEAD^{tree}"]).unwrap(),
                    porcelain: String::new(),
                })
                .unwrap(),
            )
            .unwrap();
            observations.push(artifact(&path).unwrap());
        }
        let built = stage.join("built");
        fs::write(&built, b"staged executable").unwrap();
        let built = artifact(&built).unwrap();
        let input = |names: &[&str]| {
            let path = stage.join(format!("build-input-{}.json", names.len()));
            let staging = StagingManifest {
                schema: "tuning-campaign-staging-v1".into(),
                source_before: observations[0].clone(),
                source_after: observations[1].clone(),
                executables: names
                    .iter()
                    .map(|name| (Token::new(*name).unwrap(), built.clone()))
                    .collect(),
            };
            fs::write(&path, encoded(&staging).unwrap()).unwrap();
            path
        };
        let coding = coding_declaration();
        assert!(stage_executables(
            &stage,
            &input(&["coding-producer", "composer", "core-producer", "driver"]),
            &coding
        )
        .is_err());
        stage_executables(
            &stage,
            &input(&["coding-producer", "composer", "driver"]),
            &coding,
        )
        .unwrap();
        for name in coding.executables() {
            assert_eq!(
                artifact(&stage.join("bin").join(name)).unwrap().sha256,
                built.sha256
            );
        }
        let reports: BTreeMap<String, ArtifactIdentity> =
            ["self-check", "list-grid", "capability-report"]
                .into_iter()
                .map(|mode| {
                    let name = format!("coding-{mode}");
                    let path = stage.join(format!("{name}.json"));
                    fs::write(&path, b"{}").unwrap();
                    (name, artifact(&path).unwrap())
                })
                .collect();
        validate_preflight_identities(&stage, &reports, &coding).unwrap();
        assert!(validate_preflight_identities(&stage, &reports, &seam_declaration()).is_err());
    }

    #[test]
    fn imported_core_and_algebra_are_staged_and_reopened_beside_conservative_probes() {
        let scratch_root = scratch("gf2-driver-coding-import");
        let root = fs::canonicalize(scratch_root.path()).unwrap();
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        let declaration = coding_declaration();
        let [core, algebra] = ["core", "algebra"].map(|name| declaration.imported(name).unwrap());
        let campaign = Token::new(format!("{}19700101t000000z-1", declaration.prefix())).unwrap();
        let probe = Sha256Digest::of(b"{}");
        // The probe composition carries both imported wrappers.
        let sections: serde_json::Map<String, Value> = [core, algebra]
            .into_iter()
            .map(|imported| {
                let wrapper = section_wrapper(
                    &imported.envelope.read(&repository_root().unwrap()).unwrap(),
                    &imported.section,
                )
                .unwrap();
                (imported.section.clone(), wrapper)
            })
            .collect();
        let reference = root.join("reference.json");
        fs::write(&reference, encoded(&json!({"sections": sections})).unwrap()).unwrap();
        let reference_sha256 = Sha256Digest::of(&fs::read(&reference).unwrap());
        // Accepts a staged import only in its own composition slot, beside a
        // probe in the other.
        let composer = stand_in(
            &root.join("composer"),
            &format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\nset -C\nsum() {{ sha256sum < \"$1\" | cut -d' ' -f1; }}\necho \"$1\" >> {root}/calls\ncase \"$1\" in\n  core-owner|algebra-owner) printf '{{}}' > \"$2\" ;;\n  complete) case \"$(sum \"$2\") $(sum \"$3\")\" in\n    \"{core} {probe}\"|\"{probe} {algebra}\") cat {reference} > \"$4\" ;;\n    *) exit 5 ;;\n  esac ;;\n  *) exit 2 ;;\nesac\n",
                root = root.display(),
                core = core.envelope.sha256.as_str(),
                algebra = algebra.envelope.sha256.as_str(),
                probe = probe.as_str(),
                reference = reference.display(),
            ),
        );
        let channels = SessionChannels::for_stage(&stage).unwrap();
        let mut log = ExecutionLog::create_new(&stage, campaign.as_str(), "session-1").unwrap();
        log.append(JournalEvent::CampaignStart, None, json!({}))
            .unwrap();
        for (imported, other) in [(core, "algebra"), (algebra, "core")] {
            let evidence = import_owner(
                &repository_root().unwrap(),
                &channels,
                &campaign,
                RecordedSource {
                    revision: &"0".repeat(40),
                    dirty: false,
                },
                &composer,
                imported,
                &mut log,
            )
            .unwrap();
            assert_eq!(evidence.owner, imported.owner);
            assert_eq!(evidence.source, imported.envelope);
            assert_eq!(evidence.staged.path, stage.join(imported.name.envelope()));
            assert_eq!(evidence.staged.sha256, imported.envelope.sha256);
            let record: Value = read_json(&evidence.reopen.path).unwrap();
            assert_eq!(record["staged"]["sha256"], json!(imported.envelope.sha256));
            assert_eq!(record["probe_complete"]["sha256"], json!(reference_sha256));
            assert_eq!(record[format!("probe_{other}")]["sha256"], json!(probe));
            assert!(record
                .get(format!("probe_{}", imported.name.as_str()))
                .is_none());
        }
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            "algebra-owner\ncomplete\ncore-owner\ncomplete\n"
        );
        assert_eq!(journaled(&stage, &campaign, "orchestration-start"), 4);
        assert_eq!(journaled(&stage, &campaign, "orchestration-exit"), 4);
    }

    #[test]
    fn coding_composition_joins_three_owner_envelopes_in_composition_order() {
        let scratch_root = scratch("gf2-driver-coding-composition");
        let root = fs::canonicalize(scratch_root.path()).unwrap();
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        let declaration = coding_declaration();
        let campaign = Token::new(format!("{}19700101t000000z-1", declaration.prefix())).unwrap();
        let revision = "0".repeat(40);
        for owner in Owner::ALL {
            fs::write(stage.join(owner.envelope()), owner.as_str()).unwrap();
        }
        let composer = stand_in(
            &root.join("composer"),
            &format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\nset -C\necho run >> {root}/calls\ntest \"$1\" = complete || exit 2\ntest \"$(cat \"$2\" \"$3\" \"$4\")\" = corealgebracoding || exit 4\ntest \"$6 $8 $9\" = \"{campaign} {revision} true\" || exit 6\nprintf three-owner > \"$5\"\n",
                root = root.display(),
                campaign = campaign.as_str(),
            ),
        );
        let mut log = ExecutionLog::create_new(&stage, campaign.as_str(), "session-1").unwrap();
        log.append(JournalEvent::CampaignStart, None, json!({}))
            .unwrap();
        // The second call resumes from the recorded candidate.
        for _ in 0..2 {
            compose_complete(
                &stage,
                &campaign,
                RecordedSource {
                    revision: &revision,
                    dirty: true,
                },
                &composer,
                &declaration,
                &mut log,
            )
            .unwrap();
        }
        assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "run\n");
        assert_eq!(
            fs::read(stage.join("complete.json")).unwrap(),
            b"three-owner"
        );
        let composition: Value = read_json(&stage.join("composition.json")).unwrap();
        assert_eq!(composition["source_dirty"], json!(true));
        for owner in Owner::ALL {
            assert_eq!(
                composition[owner.as_str()],
                serde_json::to_value(artifact(&stage.join(owner.envelope())).unwrap()).unwrap()
            );
        }
        assert_eq!(
            composition["output"]["sha256"],
            json!(Sha256Digest::of(b"three-owner"))
        );
        let records = ExecutionLog::validate_prefix(
            &fs::read(stage.join("execution.log")).unwrap(),
            campaign.as_str(),
        )
        .unwrap();
        for event in [JournalEvent::Composition, JournalEvent::CompositionReopen] {
            assert!(records.iter().any(|record| record.event == event));
        }
    }
}

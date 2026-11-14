//! Zen 3 benchmark protocol runner: paired, interleaved A/B cells under the
//! canonical quiet-host lock, with the shared append-only execution log and
//! checkpoint/resume primitives.
//!
//! # Usage
//!
//! `run <stage> <plan.json>` executes unfinished cells inside the lock wrapper
//! and pauses or completes; `finalize <stage> <out-dir>` assembles the receipt
//! directory from the stage after the wrapper returns. The first session
//! freezes the campaign's configuration and records the producing digests in
//! the stage; later sessions and finalize read them from there, so a commit
//! during an interruption leaves resume unaffected. Every arm is a fresh
//! child process speaking the canonical child-v2 framing. Under protocol
//! version 4 a resumed session journals `cell-abandoned` for a cell attempt
//! that an interruption left unfinished, then measures that cell again from
//! its first pair. `smoke <plan.json>` drives the same arms untimed;
//! `tuning_campaign_support::arm::smoke` states that contract.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tuning_campaign_support::abtest::{bootstrap_seed, median, pair_orders, ArmOrder};
use tuning_campaign_support::arm::{
    dispatch_arm, validate_cell, ArmRequest, CellValidation, JournalObserver, PairPosition,
    SmokeRecord,
};
use tuning_campaign_support::campaign::{LockEvidence, Token};
use tuning_campaign_support::host::{
    inherited_lock, resolve_core_arm, CpuAffinity, HostObservation,
};
use tuning_campaign_support::journal::{
    atomic_replace, remove_stale_temporaries, CheckpointStore, ExecutionLog, JournalEvent,
    JournalRecord, ResumeIdentity, TerminalState,
};
use tuning_campaign_support::outcome::{claim, qualifies, summarize_cell, OutcomeContext};
use tuning_campaign_support::protocol::{
    sha256_hex, ArtifactPin, CellDeclaration, FamilyAddendum, PlanCell, RunnerPlan, SharedInput,
    CONFIGURATION_ADDENDUM, RUNNER_LIFECYCLE_SCHEMA,
};
use tuning_campaign_support::provenance::{ProducingInputs, ProducingSnapshot};
use tuning_campaign_support::receipt::{
    validate_decoder_settings, validate_timed_execution, ArmRecord, BenchmarkReceipt,
    CampaignFacts, CellAbandonment, CellAttempts, CellRecord, CellStatus, CheckpointRecord,
    ExecutionRecord, LockRecord, LogRecord, PairRecord, SourceIdentity, WorkerReport,
    CHECKPOINT_DIR, LOG_FILE, PLAN_FILE, RECEIPT_FILE,
};
use tuning_campaign_support::repository::{repository_root, CONFIGURATION_DIRECTORY};

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn command_text(program: &str, args: &[&str], cwd: &Path) -> io::Result<String> {
    let output = Command::new(program).args(args).current_dir(cwd).output()?;
    if !output.status.success() {
        return Err(invalid(format!("{program} {args:?} failed")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn invocation_root() -> io::Result<PathBuf> {
    let cwd = fs::canonicalize(".")?;
    if repository_root()? != cwd {
        return Err(invalid(
            "the runner must be invoked from the repository root",
        ));
    }
    Ok(cwd)
}

fn source_identity(root: &Path, producing: ProducingSnapshot) -> io::Result<SourceIdentity> {
    Ok(SourceIdentity {
        revision: command_text("git", &["rev-parse", "HEAD"], root)?,
        producing,
    })
}

fn utc_compact() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("{now}")
}

fn canonical_json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(io::Error::other)
}

fn read_plan(path: &Path) -> io::Result<(RunnerPlan, Vec<u8>)> {
    let bytes = fs::read(path)?;
    let plan = RunnerPlan::decode(&bytes).map_err(invalid)?;
    Ok((plan, bytes))
}

fn load_addendum(bytes: &[u8], plan: &RunnerPlan) -> io::Result<FamilyAddendum> {
    let addendum = FamilyAddendum::decode(bytes).map_err(invalid)?;
    addendum
        .validate()
        .map_err(|errors| invalid(format!("addendum invalid: {}", errors.join("; "))))?;
    plan.validate(&addendum)
        .map_err(|errors| invalid(format!("plan invalid: {}", errors.join("; "))))?;
    Ok(addendum)
}

fn arm_records(plan: &RunnerPlan) -> io::Result<BTreeMap<String, ArmRecord>> {
    let mut arms = BTreeMap::new();
    for (name, arm) in &plan.arms {
        let path = fs::canonicalize(&arm.executable)?;
        let bytes = fs::read(&path)?;
        arms.insert(
            name.clone(),
            ArmRecord {
                build: arm.build,
                description: arm.description.clone(),
                executable_path: arm.executable.clone(),
                executable_sha256: sha256_hex(&bytes),
                arguments: arm.arguments.clone(),
                environment: arm.environment.clone(),
                rustflags: arm.rustflags.clone(),
                tuning_profile: arm.tuning_profile.as_ref().map(|profile| {
                    tuning_campaign_support::receipt::TuningProfilePin {
                        id: profile.id.clone(),
                        sha256: profile.sha256.clone(),
                    }
                }),
            },
        );
    }
    Ok(arms)
}

/// What a campaign fixes in its first session and every later session reads
/// back: pins of the frozen configuration and the producing-source record.
struct FrozenInputs {
    protocol: ArtifactPin,
    contract: ArtifactPin,
    addendum: ArtifactPin,
    source: SourceIdentity,
}

impl FrozenInputs {
    /// Copies the live configuration into a stage whose campaign has not begun
    /// and records the producing digests. A start interrupted before its
    /// execution log opens freezes again.
    fn freeze(root: &Path, stage: &Path, plan: &RunnerPlan) -> io::Result<Self> {
        let directory = stage.join(CONFIGURATION_DIRECTORY);
        fs::create_dir_all(&directory)?;
        let freeze = |relative: &str, file: &str| -> io::Result<(ArtifactPin, Vec<u8>)> {
            let pin = ArtifactPin::capture(root, relative)?;
            let bytes = pin.verify_content(root).map_err(invalid)?;
            atomic_replace(&directory.join(file), &bytes)?;
            Ok((pin, bytes))
        };
        let (addendum, addendum_bytes) = freeze(&plan.addendum, CONFIGURATION_ADDENDUM)?;
        let family = FamilyAddendum::decode(&addendum_bytes).map_err(invalid)?;
        // Snapshot the protocol edition the addendum names.
        let shared = |input: SharedInput, identity: &str| {
            freeze(&input.locate(root, identity)?, input.configuration_file()).map(|(pin, _)| pin)
        };
        let protocol = shared(
            SharedInput::Protocol,
            &SharedInput::protocol_identity(family.protocol.version),
        )?;
        let contract = shared(SharedInput::Contract, &SharedInput::contract_identity())?;
        let producing =
            ProducingInputs::capture(root, &plan.producing_manifest_path(&protocol.path))?;
        Ok(Self {
            source: source_identity(root, producing)?,
            protocol,
            contract,
            addendum,
        })
    }

    /// The inputs a campaign's opening record fixed, once the stage's frozen
    /// copies match them.
    fn recorded(stage: &Path, first: &CampaignFacts) -> io::Result<Self> {
        for (pin, file) in [
            (&first.protocol, SharedInput::Protocol.configuration_file()),
            (&first.contract, SharedInput::Contract.configuration_file()),
            (&first.addendum, CONFIGURATION_ADDENDUM),
        ] {
            pin.verify_frozen(stage, file).map_err(invalid)?;
        }
        Ok(Self {
            protocol: first.protocol.clone(),
            contract: first.contract.clone(),
            addendum: first.addendum.clone(),
            source: first.source.clone(),
        })
    }
}

/// This session's facts: `frozen` as the campaign fixed it, and the host, arms
/// and toolchain as they are observed now.
fn facts(
    root: &Path,
    stage: &Path,
    plan: &RunnerPlan,
    plan_bytes: &[u8],
    frozen: FrozenInputs,
) -> io::Result<CampaignFacts> {
    let FrozenInputs {
        protocol,
        contract,
        addendum,
        source,
    } = frozen;
    let family = FamilyAddendum::decode(
        &addendum
            .verify_frozen(stage, CONFIGURATION_ADDENDUM)
            .map_err(invalid)?,
    )
    .map_err(invalid)?;
    let producing = source.producing.clone();
    let host = (family.protocol.version >= 2)
        .then(HostObservation::observe)
        .transpose()?;
    let arms = arm_records(plan)?;
    let (settings, settings_deviation) = plan.settings();
    let identity = ResumeIdentity {
        protocol_digest: protocol.sha256.clone(),
        source_revision: source.revision.clone(),
        source_sha256: producing.identity_sha256()?,
        ordered_work_manifest_sha256: sha256_hex(&canonical_json(&plan.cells)?),
        process_descriptors_sha256: sha256_hex(&canonical_json(&arms)?),
        executable_sha256: arms
            .iter()
            .map(|(name, arm)| (name.clone(), arm.executable_sha256.clone()))
            .collect(),
        behavior_sha256: producing.behavior_sha256.clone(),
        lifecycle_schema: RUNNER_LIFECYCLE_SCHEMA.to_owned(),
        lifecycle_behavior_sha256: producing.lifecycle_sha256()?,
        feature_contract: "release".to_owned(),
        thread_contract: format!(
            "RAYON_NUM_THREADS={}",
            env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "unset".into())
        ),
        host_identity: CpuAffinity::observe()?.host_identity()?,
    };
    Ok(CampaignFacts {
        host,
        trial_ledger: None,
        plan_sha256: sha256_hex(plan_bytes),
        identity,
        protocol,
        contract,
        addendum,
        source,
        toolchain: command_text("rustc", &["--version"], root)?,
        settings,
        settings_deviation,
        arms,
    })
}

/// The opening record of the execution log at `log_path`.
///
/// Validates the complete lines only: the session's resume recovers an append
/// an interruption tore off. Also returns whether a validation session opened
/// the stage.
fn campaign_start(log_path: &Path, campaign_id: &str) -> io::Result<(CampaignFacts, bool)> {
    let bytes = fs::read(log_path)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |last| last + 1);
    let records = ExecutionLog::validate_prefix(&bytes[..complete], campaign_id)?;
    let first = records
        .first()
        .filter(|record| record.event == JournalEvent::CampaignStart)
        .ok_or_else(|| invalid("log lacks campaign-start"))?;
    let facts = serde_json::from_value(first.details.clone())
        .map_err(|error| invalid(format!("campaign-start facts do not decode: {error}")))?;
    Ok((facts, validation_stage(&records)))
}

/// What a session dispatches over the plan's cells.
///
/// The session loop, the execution log and the checkpoint store are the same
/// in both; the dispatch decides what each cell sends its arms and, with it,
/// whether the session holds the host lock and reserves a ledger attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionDispatch {
    /// The counterbalanced timed pairs of a campaign cell.
    Timed,
    /// One untimed validation dispatch per arm, as
    /// [`tuning_campaign_support::arm::smoke`] states.
    Validation,
}

/// Journal marker of a stage a validation session opened.
const DISPATCH_MODE_DIAGNOSTIC: &str = "dispatch-mode";

/// Whether these log records belong to a stage a validation session opened.
fn validation_stage(records: &[JournalRecord]) -> bool {
    records.iter().any(|record| {
        record.event == JournalEvent::DriverDiagnostic
            && record.details.get("kind").and_then(Value::as_str) == Some(DISPATCH_MODE_DIAGNOSTIC)
            && record.details.get("mode").and_then(Value::as_str) == Some("validation")
    })
}

struct Session {
    root: PathBuf,
    dispatch: SessionDispatch,
    log: ExecutionLog,
    checkpoints: CheckpointStore,
    plan: RunnerPlan,
    addendum: FamilyAddendum,
    facts: CampaignFacts,
    affinity: CpuAffinity,
    host: HostObservation,
}

fn open_session(
    root: &Path,
    stage: &Path,
    plan_path: &Path,
    dispatch: SessionDispatch,
) -> io::Result<Session> {
    let (plan, plan_bytes) = read_plan(plan_path)?;
    fs::create_dir_all(stage)?;
    let stage = fs::canonicalize(stage)?;
    let staged_plan = stage.join(PLAN_FILE);
    if staged_plan.exists() {
        if fs::read(&staged_plan)? != plan_bytes {
            return Err(invalid(
                "stage holds a different plan; a resume needs the identical plan",
            ));
        }
    } else {
        tuning_campaign_support::journal::atomic_write_new(&staged_plan, &plan_bytes)?;
    }
    let timed = dispatch == SessionDispatch::Timed;
    let log_path = stage.join(LOG_FILE);
    let resumed = log_path.exists();
    let start = resumed
        .then(|| campaign_start(&log_path, &plan.campaign_id))
        .transpose()?;
    if start
        .as_ref()
        .is_some_and(|(_, validation)| *validation == timed)
    {
        return Err(invalid(
            "the stage was opened under the other dispatch; a resume keeps it",
        ));
    }
    let first = start.map(|(first, _)| first);
    let frozen = match &first {
        Some(first) => FrozenInputs::recorded(&stage, first)?,
        None => FrozenInputs::freeze(root, &stage, &plan)?,
    };
    let mut facts = facts(root, &stage, &plan, &plan_bytes, frozen)?;
    let addendum_bytes = facts
        .addendum
        .verify_frozen(&stage, CONFIGURATION_ADDENDUM)
        .map_err(invalid)?;
    let addendum = load_addendum(&addendum_bytes, &plan)?;
    let protocol_text = facts
        .protocol
        .verify_frozen(&stage, SharedInput::Protocol.configuration_file())
        .map_err(invalid)?;
    if !String::from_utf8_lossy(&protocol_text).contains(&format!(
        "Protocol `zen3-benchmark-protocol` version {}.",
        addendum.protocol.version
    )) {
        return Err(invalid(
            "protocol document version differs from frozen addendum",
        ));
    }
    let holder = timed
        .then(|| inherited_lock(Path::new(&plan.lock_path)))
        .transpose()?;
    if addendum.protocol.version >= tuning_campaign_support::protocol::FROZEN_PROTOCOL_VERSION {
        if !tuning_campaign_support::protocol::freeze_precedes(
            &addendum.frozen,
            &facts
                .host
                .as_ref()
                .ok_or_else(|| invalid("versioned protocol lacks host observation"))?
                .observed_utc,
        ) {
            return Err(invalid("addendum freeze timestamp is after campaign start"));
        }
        if timed {
            let candidates = tuning_campaign_support::trial_ledger::candidate_ids(
                &addendum,
                &plan,
                &facts.arms,
            )?;
            let open = if first.is_some() {
                tuning_campaign_support::trial_ledger::resume_reservation
            } else {
                tuning_campaign_support::trial_ledger::reserve
            };
            facts.trial_ledger = Some(open(
                root,
                &addendum,
                &plan.campaign_id,
                &facts.addendum.sha256,
                &candidates,
            )?);
        }
    }
    let session_id = format!("session-{}-{}", utc_compact(), std::process::id());
    let mut log = if resumed {
        ExecutionLog::resume(&log_path, plan.campaign_id.clone(), session_id)?
    } else {
        ExecutionLog::create_new(&stage, plan.campaign_id.clone(), session_id)?
    };
    log.announce(io::stdout().lock())?;
    if let Some(first) = &first {
        if !first.resume_equivalent(&facts) {
            return Err(invalid(
                "resume identity differs from the campaign-start facts",
            ));
        }
    } else {
        log.append(
            JournalEvent::CampaignStart,
            None,
            serde_json::to_value(&facts)?,
        )?;
    }
    log.append(
        JournalEvent::OrchestrationStart,
        None,
        json!({"kind": "execution-log-announced", "path": log.path()}),
    )?;
    if !timed {
        log.append(
            JournalEvent::DriverDiagnostic,
            None,
            json!({"kind": DISPATCH_MODE_DIAGNOSTIC, "mode": "validation"}),
        )?;
    }
    let checkpoint_root = stage.join(CHECKPOINT_DIR);
    let mut checkpoints = if checkpoint_root.join("manifest.json").exists() {
        CheckpointStore::resume(
            &checkpoint_root,
            plan.campaign_id.clone(),
            facts.identity.clone(),
        )?
    } else {
        CheckpointStore::create_new(
            &checkpoint_root,
            plan.campaign_id.clone(),
            facts.identity.clone(),
        )?
    };
    if let Some(recovery) = checkpoints.pending_recovery().cloned() {
        log.append(
            JournalEvent::PendingRecovery,
            None,
            serde_json::to_value(&recovery)?,
        )?;
        checkpoints.acknowledge_pending_recovery(&recovery.recovery_id)?;
    }
    let host = facts
        .host
        .clone()
        .map(Ok)
        .unwrap_or_else(HostObservation::observe)?;
    log.append(
        JournalEvent::DriverDiagnostic,
        None,
        json!({"kind": "host-observation", "observation": host}),
    )?;
    if let Some(holder) = holder {
        let evidence = LockEvidence {
            lock_path: fs::canonicalize(&plan.lock_path)?,
            holder_pid: holder,
            observation: Token::new("inherited-fd-and-independent-flock-conflict")?,
        };
        log.append(JournalEvent::LockHold, None, json!({"evidence": evidence}))?;
    }
    log.append(
        JournalEvent::DriverDiagnostic,
        None,
        json!({
            "kind": "workers",
            "environment_rayon_threads": env::var("RAYON_NUM_THREADS").ok(),
            "runner_threads": 1,
        }),
    )?;
    let affinity = host.affinity.clone();
    Ok(Session {
        root: root.to_path_buf(),
        dispatch,
        log,
        checkpoints,
        plan,
        addendum,
        facts,
        affinity,
        host,
    })
}

fn set_affinity(cpus: &[u32]) -> io::Result<()> {
    let mut set = rustix::thread::CpuSet::new();
    for cpu in cpus {
        set.set(*cpu as usize);
    }
    rustix::thread::sched_setaffinity(None, &set)?;
    Ok(())
}

fn run_arm(
    session: &mut Session,
    cell_id: &str,
    key: &str,
    arm_name: &str,
    role: PairPosition,
    pair: u32,
    request: &ArmRequest,
) -> io::Result<ExecutionRecord> {
    let arm = session
        .plan
        .arms
        .get(arm_name)
        .ok_or_else(|| invalid("unknown arm"))?
        .clone();
    let executable = PathBuf::from(
        &session
            .facts
            .arms
            .get(arm_name)
            .ok_or_else(|| invalid("unknown arm"))?
            .executable_path,
    );
    let case = json!({"key": key, "cell_id": cell_id, "arm": arm_name, "role": role, "pair": pair});
    let start = Instant::now();
    let timeout = Duration::from_secs(session.facts.settings.child_timeout_seconds);
    let mut journal = JournalObserver::new(&mut session.log, case.clone());
    let parsed = dispatch_arm(&executable, &arm, request, timeout, &mut journal)?;
    let spawned_pid = journal.pid;
    if session.addendum.protocol.version >= 3 {
        if let Some(decoder) = &request.decoder {
            let quality = parsed
                .quality
                .as_ref()
                .ok_or_else(|| invalid("decoder omitted quality"))?;
            tuning_campaign_support::receipt::validate_frame_quality(quality, decoder)
                .map_err(invalid)?;
        }
    }

    if parsed.windows.len() != request.windows as usize
        || parsed
            .windows
            .iter()
            .any(|window| window.calls == 0 || window.elapsed_ns == 0)
    {
        return Err(invalid(format!(
            "arm {arm_name} returned an invalid window set"
        )));
    }
    let mut values: Vec<f64> = parsed
        .windows
        .iter()
        .map(|window| window.ns_per_call())
        .collect();
    let ns_per_call = median(&mut values).map_err(invalid)?;
    let execution = ExecutionRecord {
        quality: parsed.quality.clone(),
        calibrated: parsed.calibrated,
        arm: arm_name.to_owned(),
        pid: spawned_pid,
        windows: parsed.windows,
        ns_per_call,
        cache_state_applied: parsed.cache_state_applied,
        workers_observed: parsed.workers_observed,
        cpus_observed: parsed.cpus_observed,
        selected_path: parsed.selected_path,
        conversion: parsed.conversion,
        elapsed_ns: start.elapsed().as_nanos() as u64,
    };
    session.log.append(
        JournalEvent::ExecutionProgress,
        Some(case),
        json!({"ns_per_call": ns_per_call, "windows": execution.windows, "quality": parsed.quality}),
    )?;
    Ok(execution)
}

/// Journal case of a cell's start, abandonment, checkpoint and completion
/// records; the cell ID is its checkpoint key.
fn cell_case(cell: &PlanCell) -> Value {
    json!({"key": cell.cell_id, "cell_id": cell.cell_id, "case": cell.case})
}

/// Measures one cell's counterbalanced timed pairs and claims its effect.
fn measure_pairs(
    session: &mut Session,
    plan_cell: &PlanCell,
    declared: &CellDeclaration,
    key: &str,
    case: &Value,
) -> io::Result<CellRecord> {
    let settings = session.facts.settings;
    let mut record = CellRecord {
        cell_id: plan_cell.cell_id.clone(),
        key: key.to_owned(),
        role: declared.role,
        baseline_arm: plan_cell.baseline_arm.clone(),
        candidate_arm: plan_cell.candidate_arm.clone(),
        core_arm: declared.core_arm,
        resolved_cpus: Vec::new(),
        status: CellStatus::Unavailable,
        unavailable_reason: None,
        pairs: Vec::new(),
        claimed: None,
        decoder_quality: None,
        checkpoint_sha256: None,
    };
    match resolve_core_arm(declared.core_arm, &session.host.topology, &session.affinity) {
        Err(reason) => {
            record.unavailable_reason = Some(reason.clone());
            session.log.append(
                JournalEvent::Omission,
                Some(case.clone()),
                json!({"kind": "inapplicable-arm", "reason": reason}),
            )?;
        }
        Ok(cpus) => {
            record.resolved_cpus = cpus.clone();
            record.status = CellStatus::Measured;
            let pairs = plan_cell.pair_count(declared.role, &settings);
            let cell_seed = bootstrap_seed(session.plan.campaign_seed, key);
            let orders = pair_orders(cell_seed, pairs as usize);
            set_affinity(&cpus)?;
            let outcome = (|| -> io::Result<()> {
                for (pair, order) in orders.iter().enumerate() {
                    let request = |arm: &str, role: PairPosition| {
                        ArmRequest::timed(
                            plan_cell,
                            declared,
                            arm,
                            role,
                            pair as u32,
                            cpus.clone(),
                            &settings,
                        )
                        .map_err(invalid)
                    };
                    let baseline = plan_cell.baseline_arm.clone();
                    let candidate = plan_cell.candidate_arm.clone();
                    let (first, second) = match order {
                        ArmOrder::BaselineFirst => (
                            (PairPosition::Baseline, baseline.clone()),
                            (PairPosition::Candidate, candidate.clone()),
                        ),
                        ArmOrder::CandidateFirst => (
                            (PairPosition::Candidate, candidate.clone()),
                            (PairPosition::Baseline, baseline.clone()),
                        ),
                    };
                    let first_record = run_arm(
                        session,
                        &plan_cell.cell_id,
                        key,
                        &first.1,
                        first.0,
                        pair as u32,
                        &request(&first.1, first.0)?,
                    )?;
                    let second_record = run_arm(
                        session,
                        &plan_cell.cell_id,
                        key,
                        &second.1,
                        second.0,
                        pair as u32,
                        &request(&second.1, second.0)?,
                    )?;
                    let (baseline_record, candidate_record) = match order {
                        ArmOrder::BaselineFirst => (first_record, second_record),
                        ArmOrder::CandidateFirst => (second_record, first_record),
                    };
                    for execution in [&baseline_record, &candidate_record] {
                        validate_timed_execution(
                            execution,
                            declared,
                            &cpus,
                            session.addendum.protocol.version,
                        )
                        .map_err(|error| {
                            invalid(format!("pair {pair} arm {}: {error}", execution.arm))
                        })?;
                    }
                    if declared.decoder.is_some() {
                        let quality = tuning_campaign_support::receipt::DecoderQualityRecord {
                            baseline: baseline_record
                                .quality
                                .clone()
                                .ok_or_else(|| invalid("baseline decoder omitted quality"))?,
                            candidate: candidate_record
                                .quality
                                .clone()
                                .ok_or_else(|| invalid("candidate decoder omitted quality"))?,
                        };
                        if let Some(decoder) = &declared.decoder {
                            for arm in [&quality.baseline, &quality.candidate] {
                                validate_decoder_settings(arm, decoder).map_err(invalid)?;
                            }
                        }
                        if record.decoder_quality.as_ref().is_some_and(|prior| {
                            if session.addendum.protocol.version >= 3 {
                                !prior.baseline.same_decoder_evidence(&quality.baseline)
                                    || !prior.candidate.same_decoder_evidence(&quality.candidate)
                            } else {
                                prior != &quality
                            }
                        }) {
                            return Err(invalid("decoder quality changed across repeated timing executions on the same frozen frames"));
                        }
                        record.decoder_quality = Some(quality);
                    }
                    record.pairs.push(PairRecord {
                        index: pair as u32,
                        order: *order,
                        baseline: baseline_record,
                        candidate: candidate_record,
                    });
                }
                Ok(())
            })();
            set_affinity(session.affinity.cpus())?;
            outcome?;
            let comparisons = if let Some(pin) = &session.facts.trial_ledger {
                tuning_campaign_support::trial_ledger::verify(
                    pin,
                    &invocation_root()?,
                    &session.addendum,
                    &session.plan.campaign_id,
                    &session.facts.addendum.sha256,
                    &tuning_campaign_support::trial_ledger::candidate_ids(
                        &session.addendum,
                        &session.plan,
                        &session.facts.arms,
                    )?,
                )?
            } else {
                session.addendum.family_comparisons().max(1)
            };
            let alpha = if let Some(pin) = &session.facts.trial_ledger {
                tuning_campaign_support::trial_ledger::attempt_alpha(
                    pin,
                    &invocation_root()?,
                    &session.addendum,
                )?
            } else {
                settings.family_alpha
            };
            let corrected_alpha = alpha / f64::from(comparisons);
            record.claimed = Some(
                claim(
                    &record.pairs,
                    session.addendum.margins(declared),
                    settings.bootstrap_resamples,
                    corrected_alpha,
                    cell_seed,
                )
                .map_err(invalid)?,
            );
        }
    }
    Ok(record)
}

/// Drives one cell's arms once in the untimed validation position, journaling
/// each child under its own case.
fn validate_dispatches(session: &mut Session, plan_cell: &PlanCell) -> io::Result<CellValidation> {
    let timeout = Duration::from_secs(session.facts.settings.child_timeout_seconds);
    let mut journal = JournalObserver::new(&mut session.log, Value::Null);
    validate_cell(
        &session.root,
        &session.plan,
        &session.addendum,
        plan_cell,
        timeout,
        &mut journal,
    )
}

/// Runs one cell of the session's dispatch, checkpoints what it produced and
/// journals the cell's completion.
fn measure_cell(session: &mut Session, index: usize) -> io::Result<()> {
    let plan_cell = session.plan.cells[index].clone();
    let key = plan_cell.cell_id.clone();
    let declared = session
        .addendum
        .cell(&plan_cell.cell_id)
        .cloned()
        .ok_or_else(|| invalid("undeclared cell"))?;
    let case = cell_case(&plan_cell);
    session.log.append(
        JournalEvent::CellStart,
        Some(case.clone()),
        json!({"role": declared.role, "core_arm": declared.core_arm}),
    )?;
    let (accepted, completion) = match session.dispatch {
        SessionDispatch::Timed => {
            let record = measure_pairs(session, &plan_cell, &declared, &key, &case)?;
            let completion = json!({
                "status": record.status,
                "pairs": record.pairs.len(),
                "claimed": record.claimed,
            });
            (
                session.checkpoints.accept(&key, &case, &record)?,
                completion,
            )
        }
        SessionDispatch::Validation => {
            let validation = validate_dispatches(session, &plan_cell)?;
            let completion = json!({"arms": validation.arms.len(), "windows": 0});
            (
                session.checkpoints.accept(&key, &case, &validation)?,
                completion,
            )
        }
    };
    session.log.append(
        JournalEvent::CheckpointAccepted,
        Some(case.clone()),
        json!({"sha256": accepted.sha256, "path": accepted.path}),
    )?;
    session
        .log
        .append(JournalEvent::CellComplete, Some(case), completion)?;
    Ok(())
}

/// Drives the plan's unfinished cells under `dispatch`, then pauses or
/// completes.
///
/// One invocation runs at most the plan's cells-per-session budget and pauses
/// at it; the next resumes from the checkpoints without repeating a completed
/// cell. Exit code 3 reports the pause.
fn run_session(stage: &Path, plan_path: &Path, dispatch: SessionDispatch) -> io::Result<i32> {
    let root = invocation_root()?;
    let mut session = open_session(&root, stage, plan_path, dispatch)?;
    let budget = session.plan.max_cells_per_session;
    let mut measured = 0u32;
    let outcome = (|| -> io::Result<TerminalState> {
        let attempts = if session.addendum.protocol.version >= 4 {
            let prefix = session.log.validated_synced_prefix()?;
            CellAttempts::from_journal(&ExecutionLog::validate_prefix(
                &prefix,
                &session.plan.campaign_id,
            )?)
        } else {
            CellAttempts::default()
        };
        for index in 0..session.plan.cells.len() {
            let key = session.plan.cells[index].cell_id.clone();
            if session.checkpoints.completed_unit(&key).is_some() {
                session.log.append(
                    JournalEvent::Omission,
                    Some(json!({"key": key})),
                    json!({"kind": "completed-in-prior-session"}),
                )?;
                continue;
            }
            if budget.is_some_and(|limit| measured >= limit) {
                return Ok(TerminalState::Paused);
            }
            // The unfinished attempt's samples never reached a checkpoint;
            // the cell is measured again from its first pair.
            if let Some(attempt_start) = attempts.unfinished(&key) {
                session.log.append(
                    JournalEvent::CellAbandoned,
                    Some(cell_case(&session.plan.cells[index])),
                    serde_json::to_value(CellAbandonment { attempt_start })?,
                )?;
            }
            measure_cell(&mut session, index)?;
            measured += 1;
        }
        Ok(TerminalState::Complete)
    })();
    match outcome {
        Ok(state) => {
            session
                .log
                .terminal(state, json!({"measured_cells": measured}))?;
            Ok(if state == TerminalState::Complete {
                0
            } else {
                3
            })
        }
        Err(error) => {
            session
                .log
                .terminal(TerminalState::Failed, json!({"error": error.to_string()}))?;
            Err(error)
        }
    }
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

/// A stage as its own records describe it: the plan it pins, the validated
/// execution log, the campaign facts its campaign-start carries and the frozen
/// family addendum those facts authenticate.
struct Stage {
    /// Canonical stage directory.
    root: PathBuf,
    plan: RunnerPlan,
    plan_bytes: Vec<u8>,
    log_bytes: Vec<u8>,
    records: Vec<JournalRecord>,
    facts: CampaignFacts,
    addendum: FamilyAddendum,
    addendum_bytes: Vec<u8>,
    /// Whether a validation session opened the stage.
    validation: bool,
}

/// Reads a stage and binds its plan, execution log, campaign facts and
/// addendum to each other.
fn open_stage(stage: &Path) -> io::Result<Stage> {
    let root = fs::canonicalize(stage)?;
    let (plan, plan_bytes) = read_plan(&root.join(PLAN_FILE))?;
    let log_bytes = fs::read(root.join(LOG_FILE))?;
    let records = ExecutionLog::validate_prefix(&log_bytes, &plan.campaign_id)?;
    let facts: CampaignFacts = serde_json::from_value(
        records
            .first()
            .filter(|record| record.event == JournalEvent::CampaignStart)
            .ok_or_else(|| invalid("log lacks campaign-start"))?
            .details
            .clone(),
    )
    .map_err(|error| invalid(format!("campaign facts do not decode: {error}")))?;
    if facts.plan_sha256 != sha256_hex(&plan_bytes) {
        return Err(invalid(
            "staged plan differs from the campaign-start plan digest",
        ));
    }
    let addendum_bytes = facts
        .addendum
        .verify_frozen(&root, CONFIGURATION_ADDENDUM)
        .map_err(invalid)?;
    let addendum = FamilyAddendum::decode(&addendum_bytes).map_err(invalid)?;
    let validation = validation_stage(&records);
    Ok(Stage {
        root,
        plan,
        plan_bytes,
        log_bytes,
        records,
        facts,
        addendum,
        addendum_bytes,
        validation,
    })
}

/// The record of a stage whose validation session completed for this plan and
/// these executables, which a complete stage cannot resume to export again;
/// `None` while the stage has work left or a journal append to recover.
fn completed_smoke(stage: &Path, plan_path: &Path) -> io::Result<Option<SmokeRecord>> {
    let Ok(log) = fs::read(stage.join(LOG_FILE)) else {
        return Ok(None);
    };
    let (plan, plan_bytes) = read_plan(plan_path)?;
    let complete = log.ends_with(b"\n")
        && ExecutionLog::validate_prefix(&log, &plan.campaign_id).is_ok_and(|records| {
            validation_stage(&records)
                && records.last().map(|record| record.event) == Some(JournalEvent::Complete)
        });
    if !complete {
        return Ok(None);
    }
    let staged = open_stage(stage)?;
    if staged.plan_bytes != plan_bytes || staged.facts.arms != arm_records(&plan)? {
        return Err(invalid(
            "the stage completed under another plan or other executables",
        ));
    }
    staged_record(stage).map(Some)
}

/// The smoke's record of a completed validation stage, read from the
/// checkpoints the session accepted.
fn staged_record(stage: &Path) -> io::Result<SmokeRecord> {
    let staged = open_stage(stage)?;
    let checkpoints = CheckpointStore::resume(
        staged.root.join(CHECKPOINT_DIR),
        staged.plan.campaign_id.clone(),
        staged.facts.identity.clone(),
    )?;
    let mut cells = Vec::with_capacity(staged.plan.cells.len());
    for plan_cell in &staged.plan.cells {
        let (_case, validation): (Value, CellValidation) = checkpoints.load(&plan_cell.cell_id)?;
        cells.push(validation);
    }
    Ok(SmokeRecord::of(
        &staged.plan,
        &staged.plan_bytes,
        &staged.addendum,
        &staged.addendum_bytes,
        cells,
    ))
}

/// Projects the statistics computed by this run, before its records leave the harness.
fn run_summary(
    receipt: &BenchmarkReceipt,
    addendum: &FamilyAddendum,
    plan: &RunnerPlan,
    receipt_sha256: &str,
) -> io::Result<Value> {
    let root = invocation_root()?;
    let comparisons = if let Some(pin) = &receipt.trial_ledger {
        tuning_campaign_support::trial_ledger::verify(
            pin,
            &root,
            addendum,
            &receipt.campaign_id,
            &receipt.addendum.sha256,
            &tuning_campaign_support::trial_ledger::candidate_ids(addendum, plan, &receipt.arms)?,
        )?
    } else {
        addendum.family_comparisons().max(1)
    };
    let attempt_alpha = if let Some(pin) = &receipt.trial_ledger {
        tuning_campaign_support::trial_ledger::attempt_alpha(pin, &root, addendum)?
    } else {
        receipt.settings.family_alpha
    };
    let corrected_alpha = attempt_alpha / f64::from(comparisons);
    let context = OutcomeContext {
        addendum,
        settings: receipt.settings,
        settings_deviation: receipt.settings_deviation,
        campaign_seed: receipt.campaign_seed,
        corrected_alpha,
    };
    let cells = receipt
        .cells
        .iter()
        .map(|cell| summarize_cell(cell, &context).map_err(invalid))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(json!({"schema": "zen3-benchmark-run-summary-v1",
        "campaign_id": receipt.campaign_id, "label": receipt.label,
        "receipt_sha256": receipt_sha256,
        "verdict": "complete", "qualifies": qualifies(addendum, &cells),
        "sessions": receipt.execution_log.sessions,
        "resumed": receipt.execution_log.resumed,
        "family": {"family_id": receipt.family_id, "comparisons": comparisons,
            "family_alpha": receipt.settings.family_alpha, "attempt_alpha": attempt_alpha,
            "corrected_alpha": corrected_alpha,
            "per_comparison_confidence": 1.0 - corrected_alpha,
            "bootstrap_resamples": receipt.settings.bootstrap_resamples},
        "cells": cells}))
}

fn finalize(stage: &Path, out_dir: &Path) -> io::Result<()> {
    let root = invocation_root()?;
    let staged = open_stage(stage)?;
    if staged.validation {
        return Err(invalid(format!(
            "stage {} is a non-timed smoke stage; finalize assembles the receipt of a timed campaign",
            staged.root.display()
        )));
    }
    let Stage {
        root: stage,
        plan,
        plan_bytes,
        log_bytes,
        records,
        facts,
        addendum,
        ..
    } = staged;
    let terminal = records.iter().rev().find(|record| {
        matches!(
            record.event,
            JournalEvent::Complete
                | JournalEvent::Failed
                | JournalEvent::Paused
                | JournalEvent::BudgetExhausted
        )
    });
    if terminal.map(|record| record.event) != Some(JournalEvent::Complete) {
        return Err(invalid(
            "campaign is not complete; resume it before finalizing",
        ));
    }
    let sessions = records
        .iter()
        .filter(|record| {
            matches!(
                record.event,
                JournalEvent::CampaignStart | JournalEvent::SessionStart
            )
        })
        .count() as u32;
    let host: HostObservation = records
        .iter()
        .rev()
        .find(|record| {
            record.event == JournalEvent::DriverDiagnostic
                && record.details.get("kind").and_then(Value::as_str) == Some("host-observation")
        })
        .and_then(|record| serde_json::from_value(record.details["observation"].clone()).ok())
        .ok_or_else(|| invalid("log lacks a host observation"))?;
    let lock = records
        .iter()
        .rev()
        .find(|record| record.event == JournalEvent::LockHold)
        .ok_or_else(|| invalid("log lacks lock-hold evidence"))?;
    let evidence: LockEvidence = serde_json::from_value(lock.details["evidence"].clone())
        .map_err(|error| invalid(format!("lock evidence does not decode: {error}")))?;
    let workers = records
        .iter()
        .rev()
        .find(|record| {
            record.event == JournalEvent::DriverDiagnostic
                && record.details.get("kind").and_then(Value::as_str) == Some("workers")
        })
        .ok_or_else(|| invalid("log lacks a worker report"))?;
    let checkpoints = CheckpointStore::resume(
        stage.join(CHECKPOINT_DIR),
        plan.campaign_id.clone(),
        facts.identity.clone(),
    )?;
    let mut cells = Vec::new();
    for plan_cell in &plan.cells {
        let unit = checkpoints
            .completed_unit(&plan_cell.cell_id)
            .ok_or_else(|| invalid(format!("cell {} has no checkpoint", plan_cell.cell_id)))?
            .clone();
        let (_case, mut record): (Value, CellRecord) = checkpoints.load(&plan_cell.cell_id)?;
        record.checkpoint_sha256 = Some(unit.sha256);
        cells.push(record);
    }
    fs::create_dir_all(out_dir)?;
    fs::write(out_dir.join(PLAN_FILE), &plan_bytes)?;
    fs::write(out_dir.join(LOG_FILE), &log_bytes)?;
    copy_tree(
        &stage.join(CONFIGURATION_DIRECTORY),
        &out_dir.join(CONFIGURATION_DIRECTORY),
    )?;
    let checkpoint_out = out_dir.join(CHECKPOINT_DIR);
    fs::create_dir_all(&checkpoint_out)?;
    fs::copy(
        stage.join(CHECKPOINT_DIR).join("manifest.json"),
        checkpoint_out.join("manifest.json"),
    )?;
    copy_tree(
        &stage.join(CHECKPOINT_DIR).join("units"),
        &checkpoint_out.join("units"),
    )?;
    let manifest_bytes = fs::read(checkpoint_out.join("manifest.json"))?;
    let receipt_path = fs::canonicalize(out_dir)?
        .strip_prefix(fs::canonicalize(&root)?)
        .map_err(|_| invalid("receipt output must be inside the repository"))?
        .join(RECEIPT_FILE)
        .to_string_lossy()
        .into_owned();
    let session_hosts = if facts.host.is_some() {
        records
            .iter()
            .filter(|record| {
                record.event == JournalEvent::DriverDiagnostic
                    && record.details["kind"] == "host-observation"
            })
            .map(|record| {
                serde_json::from_value(record.details["observation"].clone()).map_err(invalid)
            })
            .collect::<io::Result<Vec<HostObservation>>>()?
    } else {
        Vec::new()
    };
    let receipt = BenchmarkReceipt {
        session_hosts,
        trial_ledger: facts.trial_ledger,
        schema: tuning_campaign_support::protocol::RECEIPT_SCHEMA_ID.into(),
        campaign_id: plan.campaign_id.clone(),
        family_id: addendum.family.id.clone(),
        issue: plan.issue.clone(),
        receipt_path,
        label: plan.label,
        campaign_seed: plan.campaign_seed,
        settings: facts.settings,
        settings_deviation: facts.settings_deviation,
        protocol: facts.protocol,
        contract: facts.contract,
        addendum: facts.addendum,
        source: facts.source,
        toolchain: facts.toolchain,
        host,
        lock: LockRecord {
            lock_path: evidence.lock_path.to_string_lossy().into_owned(),
            holder_pid: evidence.holder_pid,
            observation: evidence.observation.as_str().to_owned(),
            wrapper: String::new(),
        },
        workers: WorkerReport {
            environment_rayon_threads: workers.details["environment_rayon_threads"]
                .as_str()
                .map(str::to_owned),
            runner_threads: workers.details["runner_threads"].as_u64().unwrap_or(0) as u32,
        },
        execution_log: LogRecord {
            path: LOG_FILE.into(),
            sha256: sha256_hex(&log_bytes),
            sessions,
            resumed: sessions > 1,
        },
        checkpoints: CheckpointRecord {
            manifest_path: format!("{CHECKPOINT_DIR}/manifest.json"),
            manifest_sha256: sha256_hex(&manifest_bytes),
        },
        arms: facts.arms,
        cells,
    };
    let mut bytes = serde_json::to_vec_pretty(&receipt)?;
    bytes.push(b'\n');
    // Written last and atomically: a receipt that exists is a finished finalize.
    remove_stale_temporaries(&out_dir.join(RECEIPT_FILE))?;
    atomic_replace(
        &out_dir.join("run-summary.json"),
        &serde_json::to_vec_pretty(&run_summary(
            &receipt,
            &addendum,
            &plan,
            &sha256_hex(&bytes),
        )?)?,
    )?;
    atomic_replace(&out_dir.join(RECEIPT_FILE), &bytes)?;
    let _ = root;
    println!(
        "GF2_BENCHMARK_RECEIPT={}",
        out_dir.join(RECEIPT_FILE).display()
    );
    Ok(())
}

/// Decodes a plan and the addendum it names and validates both, measuring
/// nothing and writing nothing.
///
/// Checks typed configuration and cell semantics before a benchmark window.
fn check(plan_path: &Path) -> io::Result<i32> {
    invocation_root()?;
    let (plan, _) = read_plan(plan_path)?;
    let addendum_bytes = fs::read(&plan.addendum)?;
    let addendum = load_addendum(&addendum_bytes, &plan)?;
    println!(
        "plan {} for family {}: {} cells, {} arms, addendum {}",
        plan.campaign_id,
        addendum.family.id,
        plan.cells.len(),
        plan.arms.len(),
        plan.addendum
    );
    Ok(0)
}

/// Drives every arm of a plan's cells once, untimed, and writes the smoke's
/// record when `--record` names a path.
///
/// `tuning_campaign_support::arm::smoke` states the contract this subcommand
/// exposes. Without a stage this function resolves paths and renders the
/// record; with one it opens a validation session over the stage, which pauses
/// at the plan's cells-per-session budget, and renders the record of the whole
/// plan once that session completes.
fn smoke(plan_path: &Path, record_path: Option<&Path>, stage: Option<&Path>) -> io::Result<i32> {
    let (code, record) = match stage {
        None => {
            let root = invocation_root()?;
            (
                0,
                Some(tuning_campaign_support::arm::smoke(&root, plan_path)?),
            )
        }
        Some(stage) => match completed_smoke(stage, plan_path)? {
            Some(record) => (0, Some(record)),
            None => {
                let code = run_session(stage, plan_path, SessionDispatch::Validation)?;
                let record = (code == 0).then(|| staged_record(stage)).transpose()?;
                (code, record)
            }
        },
    };
    let Some(record) = record else {
        return Ok(code);
    };
    if let Some(path) = record_path {
        let mut bytes = serde_json::to_vec_pretty(&record)?;
        bytes.push(b'\n');
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        atomic_replace(path, &bytes)?;
    }
    let dispatches: usize = record.cells.iter().map(|cell| cell.arms.len()).sum();
    let windows: usize = record
        .cells
        .iter()
        .flat_map(|cell| cell.arms.iter().map(|arm| arm.windows))
        .sum();
    println!(
        "campaign {}: {dispatches} validation dispatches over {} cells, {windows} timing windows{}",
        record.campaign_id,
        record.cells.len(),
        record_path.map_or_else(String::new, |path| format!(" -> {}", path.display())),
    );
    Ok(code)
}

/// The smoke's `--record <path>` and `--stage <dir>`, in either order, each at
/// most once. `None` is a usage error.
fn smoke_options(options: &[&str]) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
    let (mut record, mut stage) = (None, None);
    let mut rest = options;
    while let [flag, value, tail @ ..] = rest {
        let slot = match *flag {
            "--record" => &mut record,
            "--stage" => &mut stage,
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(PathBuf::from(value));
        rest = tail;
    }
    rest.is_empty().then_some((record, stage))
}

/// Prints the [`tuning_campaign_support::arm::ValidationLaunch`] of one arm of
/// one cell as a JSON line.
fn launch(plan: &Path, cell_id: &str, arm: &str) -> io::Result<i32> {
    let launch =
        tuning_campaign_support::arm::validation_launch(&invocation_root()?, plan, cell_id, arm)?;
    println!("{}", serde_json::to_string(&launch)?);
    Ok(0)
}

fn usage() -> ! {
    eprintln!(
        "usage: benchmark-ab-runner run <stage> <plan.json> | \
         finalize <stage> <out-dir> | check <plan.json> | \
         launch <plan.json> <cell-id> <arm> | \
         smoke <plan.json> [--record <path>] [--stage <dir>]\n\
         smoke drives every arm of every declared cell once in the untimed \
         validation position: it takes no lock, opens no ledger, writes no \
         receipt, and fails an arm that reports a timing window. --stage \
         drives those dispatches through the session loop, execution log and \
         checkpoints, pausing at the plan\'s cells-per-session budget and \
         resuming without repeating a completed cell, and a complete stage \
         exports its record again without a dispatch; finalize refuses such a \
         stage. launch prints how the runner starts one arm in that position, \
         without starting it."
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [_, "run", stage, plan] => {
            run_session(Path::new(stage), Path::new(plan), SessionDispatch::Timed)
        }
        [_, "finalize", stage, out_dir] => {
            finalize(Path::new(stage), Path::new(out_dir)).map(|()| 0)
        }
        [_, "check", plan] => check(Path::new(plan)),
        [_, "launch", plan, cell, arm] => launch(Path::new(plan), cell, arm),
        [_, "smoke", plan, options @ ..] => match smoke_options(options) {
            Some((record, stage)) => smoke(Path::new(plan), record.as_deref(), stage.as_deref()),
            None => usage(),
        },
        _ => usage(),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("benchmark-ab-runner: {error}");
            let _ = io::stderr().flush();
            std::process::exit(1);
        }
    }
}

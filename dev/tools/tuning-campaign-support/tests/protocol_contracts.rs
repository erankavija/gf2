//! Behavioral contracts for current benchmark configuration and fresh runs.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tuning_campaign_support::abtest::{
    bonferroni_confidence, bootstrap_seed, decide, pair_orders, paired_bootstrap_speedup, ArmOrder,
    BootstrapInterval, Decision, Margins, PairedObservation, SplitMix64,
};
use tuning_campaign_support::host::CoreArm;
use tuning_campaign_support::journal::{ExecutionLog, JournalEvent, JournalRecord};
use tuning_campaign_support::outcome::{
    claim, qualifies, summarize_cell, CellOutcome, CellSummary, OutcomeContext,
};
use tuning_campaign_support::protocol::{
    sha256_hex, ArmBuilds, Batching, BuildIdentity, CacheState, CellDeclaration, CellObjective,
    CellRole, CodeIdentity, CodewordSource, ComplexityBudget, DecoderArmKind, DecoderCell,
    DecoderInput, EffectRule, FamilyAddendum, FamilyIdentity, FamilyPurpose, FamilyWise, Frozen,
    Holdout, MetricKind, Normalization, NormalizationKind, Precision, ProtocolRef,
    QualityTolerance, ResolutionEvidence, Scaling, Schedule, SearchBudget, SharedInput, Stopping,
    StoppingKind, WorkerDeclaration, Workload, ADDENDUM_SCHEMA_ID, FROZEN_PROTOCOL_VERSION,
    PROTOCOL_ID, PROTOCOL_VERSION, SHARED_PRODUCING_MANIFEST, SHARED_SETTINGS,
};
use tuning_campaign_support::provenance::ProducingInputs;
use tuning_campaign_support::receipt::{
    validate_timed_execution, ArmQuality, BenchmarkReceipt, CellRecord, CellStatus,
    DecoderArmSettings, DecoderQualityRecord, ExecutionRecord, IterationDistribution, PairRecord,
    WindowRecord, LOG_FILE, RECEIPT_FILE,
};
use tuning_campaign_support::repository::{repository_root, CONFIGURATION_DIRECTORY};
use tuning_campaign_support::scratch::Scratch;

fn scratch(name: &str) -> Scratch {
    tuning_campaign_support::scratch::scratch(&format!("gf2-f547c394-{name}"))
}

/// Scratch-repository locations of the shared documents and family addenda.
const PROTOCOL_DOC: &str = "protocol/protocol.md";

const CONTRACT_DOC: &str = "contract/measurement-contract.md";

const ADDENDUM_DOC: &str = "campaign/addendum-fixture.json";

fn put(root: &Path, relative: &str, bytes: &[u8]) {
    let target = root.join(relative);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(target, bytes).unwrap();
}

fn live(input: SharedInput, identity: &str) -> (String, Vec<u8>) {
    let root = repository_root().unwrap();
    let path = input.locate(&root, identity).unwrap();
    let bytes = fs::read(root.join(&path)).unwrap();
    (path, bytes)
}

#[test]
fn byte_identical_shared_document_copies_are_one_live_document() {
    let root = scratch("shared-copies");
    let identity = SharedInput::contract_identity();
    let contract = format!("# {identity}\n");
    for directory in ["live", "copies/first"] {
        put(
            &root,
            &format!("{directory}/measurement-contract.md"),
            contract.as_bytes(),
        );
    }
    git(&root, &["init", "-q"]);
    assert_eq!(
        SharedInput::Contract.locate(&root, &identity).unwrap(),
        "copies/first/measurement-contract.md"
    );
    put(
        &root,
        "edited/measurement-contract.md",
        format!("{contract}\nEdited.\n").as_bytes(),
    );
    assert_eq!(
        SharedInput::Contract
            .locate(&root, &identity)
            .unwrap_err()
            .to_string(),
        "2 live measurement-contract.md files carry the identity, not one"
    );
}

fn stage_current(root: &Path) {
    let protocol = live(
        SharedInput::Protocol,
        &SharedInput::protocol_identity(PROTOCOL_VERSION),
    );
    put(root, PROTOCOL_DOC, &protocol.1);
}

fn stage_repo(root: &Path) {
    put(
        root,
        PROTOCOL_DOC,
        &live(SharedInput::Protocol, &SharedInput::protocol_identity(1)).1,
    );
    put(
        root,
        CONTRACT_DOC,
        &live(SharedInput::Contract, &SharedInput::contract_identity()).1,
    );
    fs::create_dir_all(root.join(Path::new(ADDENDUM_DOC).parent().unwrap())).unwrap();
    let source = "producer.rs";
    fs::write(root.join(source), b"fn measured_behavior() {}\n").unwrap();
    let manifest = json!({
        "schema": "tuning-campaign-producing-inputs-v1",
        "behavior_sources": [source],
        "lifecycle_sources": [source],
        "build_inputs": [source]
    });
    fs::write(
        root.join("producing-inputs.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn stage_runner_producing(root: &Path) {
    let source_root = repository_root().unwrap();
    let (protocol, _) = live(
        SharedInput::Protocol,
        &SharedInput::protocol_identity(PROTOCOL_VERSION),
    );
    let manifest = Path::new(&protocol).with_file_name(SHARED_PRODUCING_MANIFEST);
    let manifest = manifest.to_str().unwrap();
    let producing = ProducingInputs::read_at(&source_root, manifest).unwrap();
    put(
        root,
        &Path::new(PROTOCOL_DOC)
            .with_file_name(SHARED_PRODUCING_MANIFEST)
            .to_string_lossy(),
        &fs::read(source_root.join(manifest)).unwrap(),
    );
    for relative in &producing.build_inputs {
        put(
            root,
            relative,
            &fs::read(source_root.join(relative)).unwrap(),
        );
    }
}

fn cell(id: &str, objective: CellObjective, role: CellRole, core_arm: CoreArm) -> CellDeclaration {
    CellDeclaration {
        cell_id: id.to_owned(),
        objective,
        role,
        workload: Workload {
            identity: "xor-fold".into(),
            size: BTreeMap::from([("words".to_owned(), 65_536)]),
            seed: 1,
        },
        metric_kind: MetricKind::KernelIsolated,
        scaling: Scaling::SingleCoreLatency,
        core_arm,
        workers: WorkerDeclaration {
            declared: 1,
            nested_pools_allowed: false,
        },
        cache_state: CacheState::Warm,
        cold_calls: None,
        builds: ArmBuilds {
            baseline: BuildIdentity::ConservativePortable,
            candidate: BuildIdentity::ConservativePortable,
        },
        conversion_costs_included: false,
        decoder: None,
    }
}

fn addendum(cells: Vec<CellDeclaration>) -> FamilyAddendum {
    FamilyAddendum {
        schema: "zen3-benchmark-addendum-v1".into(),
        protocol: ProtocolRef {
            id: PROTOCOL_ID.into(),
            version: 1,
        },
        family: FamilyIdentity {
            id: "fixture-family".into(),
            issue: "f547c394".into(),
            purpose: FamilyPurpose::KernelFamily,
            description: "deterministic fixture family".into(),
        },
        frozen: Frozen {
            frozen_utc: Some("2026-09-06T00:00:00Z".into()),
        },
        effect: EffectRule {
            worthwhile_speedup: Some(1.5),
            rationale: "fixture".into(),
            measurement_resolution: Some(0.05),
            resolution_evidence: Some(ResolutionEvidence {
                receipt: "__fixture_pilot__".into(),
                sha256: "0".repeat(64),
            }),
            equivalence_margin: Some(1.1),
            equivalence_rationale: "fixture".into(),
            material_gap_threshold: Some(1.5),
            material_gap_rationale: "fixture".into(),
        },
        complexity_budget: ComplexityBudget {
            max_new_unsafe_kernels: 0,
            max_added_source_lines: Some(100),
            maintenance_rationale: "fixture".into(),
        },
        family_wise: FamilyWise {
            alpha: 0.05,
            prior_confirmatory_trials: 0,
            prior_trials: Vec::new(),
            ledger_path: None,
        },
        search_budget: SearchBudget {
            max_pilot_trials_per_cell: 2,
            max_confirmatory_attempts_per_candidate: 1,
        },
        holdout: Holdout {
            required: false,
            cells: Vec::new(),
        },
        cells,
    }
}

fn write_addendum(root: &Path, addendum: &FamilyAddendum) {
    let relative = ADDENDUM_DOC;
    let mut bytes = serde_json::to_vec_pretty(addendum).unwrap();
    bytes.push(b'\n');
    fs::write(root.join(relative), bytes).unwrap();
}

#[test]
fn paired_bootstrap_interval_is_deterministic_and_brackets_known_ratios() {
    let mut mixer = SplitMix64::new(3);
    let observations: Vec<_> = (0..24)
        .map(|_| {
            let unit = (mixer.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
            let baseline = 100.0 * (1.0 + 0.04 * (unit - 0.5));
            PairedObservation {
                baseline_ns_per_call: baseline,
                candidate_ns_per_call: baseline / 2.0,
            }
        })
        .collect();
    let first = paired_bootstrap_speedup(&observations, 2000, 0.05, 11).unwrap();
    let second = paired_bootstrap_speedup(&observations, 2000, 0.05, 11).unwrap();
    assert_eq!(first, second);
    assert!(first.lower <= 2.0 && 2.0 <= first.upper, "{first:?}");
    assert!((first.estimate - 2.0).abs() < 1e-9);
    assert!(first.upper - first.lower < 0.2, "{first:?}");
    assert_eq!(first.seed, 11);
    assert!(paired_bootstrap_speedup(&observations[..1], 2000, 0.05, 1).is_err());
}

#[test]
fn decisions_follow_confidence_bound_margins_not_significance() {
    let margins = Margins {
        improvement: 1.5,
        equivalence: 1.1,
    };
    let interval = |lower: f64, upper: f64| BootstrapInterval {
        estimate: (lower + upper) / 2.0,
        lower,
        upper,
        confidence: 0.95,
        alpha: 0.05,
        resamples: 1000,
        seed: 1,
        pairs: 24,
    };
    assert_eq!(
        decide(&interval(1.6, 1.9), &margins).unwrap(),
        Decision::Improved
    );
    assert_eq!(
        decide(&interval(1.2, 1.4), &margins).unwrap(),
        Decision::NotWorse
    );
    assert_eq!(
        decide(&interval(0.95, 0.99), &margins).unwrap(),
        Decision::NotWorse
    );
    assert_eq!(
        decide(&interval(0.7, 0.85), &margins).unwrap(),
        Decision::Regressed
    );
    assert_eq!(
        decide(&interval(0.85, 1.3), &margins).unwrap(),
        Decision::Inconclusive
    );
    assert!(decide(
        &interval(1.0, 1.1),
        &Margins {
            improvement: 1.0,
            equivalence: 1.1
        }
    )
    .is_err());
}

#[test]
fn bonferroni_level_widens_with_the_family_and_prior_trials() {
    assert!((bonferroni_confidence(0.05, 1).unwrap() - 0.95).abs() < 1e-12);
    assert!((bonferroni_confidence(0.05, 5).unwrap() - 0.99).abs() < 1e-12);
    assert!(bonferroni_confidence(0.05, 0).is_err());
    let mut family = addendum(vec![
        cell(
            "a",
            CellObjective::Improvement,
            CellRole::Confirmatory,
            CoreArm::SingleCore,
        ),
        cell(
            "b",
            CellObjective::NonRegression,
            CellRole::Confirmatory,
            CoreArm::SingleCore,
        ),
        cell(
            "p",
            CellObjective::Improvement,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        ),
    ]);
    assert_eq!(family.family_comparisons(), 2);
    family.family_wise.prior_confirmatory_trials = 3;
    family.family_wise.prior_trials = (0..3)
        .map(|index| tuning_campaign_support::protocol::PriorTrial {
            receipt: format!("prior-{index}.json"),
            sha256: sha256_hex(&[index]),
            outcome: "fail".into(),
        })
        .collect();
    family.validate().unwrap();
    assert_eq!(family.family_comparisons(), 5);
}

#[test]
fn pair_orders_are_counterbalanced_and_seed_determined() {
    let orders = pair_orders(99, 24);
    assert_eq!(orders, pair_orders(99, 24));
    assert_ne!(orders, pair_orders(100, 24));
    for block in orders.chunks(2) {
        assert_ne!(block[0], block[1]);
    }
    assert_eq!(
        orders
            .iter()
            .filter(|order| **order == ArmOrder::BaselineFirst)
            .count(),
        12
    );
    assert_eq!(pair_orders(5, 7).len(), 7);
}

fn decoder(arm_kind: DecoderArmKind) -> DecoderCell {
    DecoderCell {
        arm_kind,
        code: CodeIdentity {
            identity: "nr-bg1-z384-mother".into(),
            n: 26_112,
            k: 8_448,
            h_sha256: sha256_hex(b"h"),
        },
        input: DecoderInput {
            llr_source: "recorded".into(),
            llr_sha256: Some(sha256_hex(b"llr")),
            frames: 1000,
            seed: 42,
            codeword_source: CodewordSource::Both,
            snr_db: 1.0,
        },
        precision: Precision::F32,
        schedule: Schedule::Flooding,
        normalization: Normalization {
            kind: NormalizationKind::NormalizedMinSum,
            factor: Some(0.75),
        },
        iteration_cap: 50,
        stopping: Stopping {
            kind: StoppingKind::Syndrome,
            crc: None,
        },
        batching: Batching {
            batch_size: 1,
            batch_fill_included: true,
        },
        quality_tolerance: QualityTolerance {
            fer_ratio_max: 1.1,
            confidence: 0.95,
        },
        rate_matching: None,
    }
}

#[test]
fn declared_margins_must_clear_resolution_at_all_three_boundaries() {
    for version in [3, PROTOCOL_VERSION] {
        let mut family = addendum(Vec::new());
        family.protocol.version = version;
        family.schema = format!("zen3-benchmark-addendum-v{version}");
        family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
        let resolution = family.effect.measurement_resolution.unwrap();
        for margin in [
            &mut family.effect.worthwhile_speedup,
            &mut family.effect.equivalence_margin,
            &mut family.effect.material_gap_threshold,
        ] {
            *margin = Some(1.0 + resolution);
        }
        let errors = family.validate().unwrap_err();
        for name in [
            "worthwhile_speedup",
            "equivalence_margin",
            "material_gap_threshold",
        ] {
            assert!(
                errors.iter().any(|error| error.contains(name)),
                "v{version} exact-resolution boundary must reject {name}: {errors:?}"
            );
        }

        for margin in [
            &mut family.effect.worthwhile_speedup,
            &mut family.effect.equivalence_margin,
            &mut family.effect.material_gap_threshold,
        ] {
            *margin = Some((1.0 + resolution) * 1.01);
        }
        family.validate().unwrap();
    }
}

#[test]
fn bootstrap_uses_declared_corrected_alpha_for_all_family_sizes() {
    let observations = vec![
        PairedObservation {
            baseline_ns_per_call: 100.0,
            candidate_ns_per_call: 100.0,
        },
        PairedObservation {
            baseline_ns_per_call: 120.0,
            candidate_ns_per_call: 80.0,
        },
    ];
    for comparisons in [1, 2, 5, 10, 25] {
        let alpha = 0.05 / f64::from(comparisons);
        let interval = paired_bootstrap_speedup(&observations, 10_000, alpha, 17).unwrap();
        assert_eq!(interval.resamples, 10_000);
        assert!((interval.confidence - (1.0 - alpha)).abs() < f64::EPSILON);
    }
    let boundary = BootstrapInterval {
        estimate: 1.2,
        lower: 1.1,
        upper: 1.3,
        confidence: 0.95,
        alpha: 0.05,
        resamples: 10_000,
        seed: 17,
        pairs: 2,
    };
    assert_eq!(
        decide(
            &boundary,
            &Margins {
                improvement: boundary.lower,
                equivalence: 1.0,
            },
        )
        .unwrap(),
        Decision::Improved,
        "a lower endpoint at the decision boundary is accepted"
    );
}

#[test]
fn flagged_windows_include_the_exact_boundary_without_pooling_arms() {
    assert_eq!(
        tuning_campaign_support::abtest::flagged_windows(&[1.0, 1.0, 1.0, 1.0, 2.0], 2.0).unwrap(),
        1
    );
    let baseline = [100.0, 100.0, 100.0, 100.0, 100.0];
    let candidate = [600.0, 600.0, 600.0, 600.0, 600.0];
    let large_effect = [10_000.0, 10_000.0, 10_000.0, 10_000.0, 10_000.0];
    assert_eq!(
        tuning_campaign_support::abtest::flagged_windows(&baseline, 2.0).unwrap(),
        0
    );
    assert_eq!(
        tuning_campaign_support::abtest::flagged_windows(&candidate, 2.0).unwrap(),
        0
    );
    assert_eq!(
        tuning_campaign_support::abtest::flagged_windows(&large_effect, 2.0).unwrap(),
        0
    );
}

#[test]
fn v1_prior_trial_receipts_must_be_repository_relative() {
    let mut family = addendum(Vec::new());
    family.family_wise.prior_confirmatory_trials = 1;
    family
        .family_wise
        .prior_trials
        .push(tuning_campaign_support::protocol::PriorTrial {
            receipt: "../outside/receipt.json".into(),
            sha256: "a".repeat(64),
            outcome: "fail".into(),
        });
    assert!(family
        .validate()
        .unwrap_err()
        .iter()
        .any(|error| error.contains("prior trial")));
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
    if args.first() == Some(&"init") {
        git(
            repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture root",
            ],
        );
    }
}

#[test]
fn runner_announces_the_log_before_work_and_resumes_without_repeating() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "runner_announces_the_log_before_work_and_resumes_without_repeating",
    ) {
        return;
    }
    let root = scratch("runner");
    let repo = root.join("repo");
    stage_repo(&repo);
    stage_runner_producing(&repo);
    let mut family = addendum(vec![
        cell(
            "first",
            CellObjective::Improvement,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        ),
        cell(
            "second",
            CellObjective::NonRegression,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        ),
        cell(
            "six",
            CellObjective::NonRegression,
            CellRole::Exploratory,
            CoreArm::PhysicalCores6,
        ),
    ]);
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    stage_current(&repo);
    family.cells[0].decoder = Some(decoder(DecoderArmKind::MatchedAlgorithm));
    family.cells[1].cache_state = CacheState::Cold;
    family.cells[1].cold_calls = Some(1000);
    family.effect.measurement_resolution = None;
    family.effect.resolution_evidence = None;
    write_addendum(&repo, &family);
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let lock = root.join("bench.lock");
    fs::write(&lock, b"").unwrap();
    let workload = env!("CARGO_BIN_EXE_ab-smoke-workload");
    let arm = |passes: &str| {
        json!({
            "build": "conservative-portable",
            "description": format!("xor-fold {passes} pass"),
            "executable": workload,
            "arguments": [],
            "environment": {"GF2_SMOKE_PASSES": passes},
            "rustflags": null,
            "tuning_profile": null
        })
    };
    let plan = json!({
        "schema": "zen3-benchmark-plan-v1",
        "campaign_id": "runner-contract",
        "producing_manifest": "producing-inputs.json",
        "issue": "f547c394",
        "label": "pilot",
        "campaign_seed": 5,
        "addendum": ADDENDUM_DOC,
        "lock_path": lock,
        "wrapper": "flock",
        "timing_override": {"windows_per_execution": 2, "window_target_ms": 3},
        "arms": {"baseline": arm("2"), "candidate": arm("1")},
        "cells": [
            {"cell_id": "first", "baseline_arm": "baseline", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 1}, "pilot_pairs": 6},
            {"cell_id": "second", "baseline_arm": "candidate", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 2}, "pilot_pairs": 6},
            {"cell_id": "six", "baseline_arm": "candidate", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 3}, "pilot_pairs": 6}
        ],
        "max_cells_per_session": 1
    });
    let plan_path = root.join("plan.json");
    fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let stage = root.join("stage");
    let runner = env!("CARGO_BIN_EXE_benchmark-ab-runner");
    let run = || {
        Command::new("flock")
            .arg("-x")
            .arg(&lock)
            .args(["taskset", "-c", "0-2", runner, "run"])
            .arg(&stage)
            .arg(&plan_path)
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    let first = run();
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert_eq!(
        first.status.code(),
        Some(3),
        "{stdout}\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        stdout.starts_with("GF2_CAMPAIGN_EXECUTION_LOG="),
        "{stdout}"
    );
    let unrelated_jit = repo.join(".jit/unrelated-session-record.json");
    fs::create_dir_all(unrelated_jit.parent().unwrap()).unwrap();
    fs::write(&unrelated_jit, b"{\"status\":\"updated\"}\n").unwrap();
    git(&repo, &["add", ".jit/unrelated-session-record.json"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "unrelated JIT metadata",
        ],
    );
    let unlocked = Command::new(runner)
        .args(["run"])
        .arg(&stage)
        .arg(&plan_path)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(!unlocked.status.success());
    let second = run();
    assert_eq!(
        second.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let unrelated_notes = repo.join("notes/unrelated-session-notes.md");
    fs::create_dir_all(unrelated_notes.parent().unwrap()).unwrap();
    fs::write(
        unrelated_notes,
        b"Unrelated working-tree notes must not change measurement identity.\n",
    )
    .unwrap();
    let third = run();
    assert_eq!(
        third.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&third.stderr)
    );
    let out = repo.join("receipts/runner-contract");
    let finalize = Command::new(runner)
        .args(["finalize"])
        .arg(&stage)
        .arg(&out)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        finalize.status.success(),
        "{}",
        String::from_utf8_lossy(&finalize.stderr)
    );
    // A finalize interrupted before its receipt rename leaves torn outputs, a
    // temporary receipt and no receipt; finalizing again reproduces the receipt.
    let receipt_bytes = fs::read(out.join(RECEIPT_FILE)).unwrap();
    fs::remove_file(out.join(RECEIPT_FILE)).unwrap();
    fs::write(out.join(LOG_FILE), b"{\"torn\"").unwrap();
    let stale = out.join(format!(".{RECEIPT_FILE}.tmp-1-2-3"));
    fs::write(&stale, b"{\"torn\"").unwrap();
    let refinalized = Command::new(runner)
        .args(["finalize"])
        .arg(&stage)
        .arg(&out)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        refinalized.status.success(),
        "{}",
        String::from_utf8_lossy(&refinalized.stderr)
    );
    assert_eq!(fs::read(out.join(RECEIPT_FILE)).unwrap(), receipt_bytes);
    assert!(!stale.exists(), "the torn receipt's temporary file remains");
    let summary: Value =
        serde_json::from_slice(&fs::read(out.join("run-summary.json")).unwrap()).unwrap();
    assert_eq!(summary["verdict"], "complete");
    assert_eq!(summary["sessions"], 3);
    assert_eq!(summary["receipt_sha256"], sha256_hex(&receipt_bytes));
    assert_eq!(summary["qualifies"], false, "a pilot never qualifies");
    for cell in summary["cells"].as_array().unwrap() {
        let measured = cell["outcome"] == "pilot";
        assert!(measured || cell["outcome"] == "unavailable", "{cell}");
        assert_eq!(cell["interval"].is_object(), measured, "{cell}");
        assert_eq!(
            cell["total_windows"],
            if measured { 24 } else { 0 },
            "{cell}"
        );
    }
    let receipt = BenchmarkReceipt::decode(&fs::read(out.join(RECEIPT_FILE)).unwrap()).unwrap();
    assert_eq!(
        receipt.source.producing.manifest_path,
        "producing-inputs.json"
    );
    assert!(receipt
        .source
        .producing
        .behavior_sha256
        .contains_key("producer.rs"));
    assert!(receipt.settings_deviation);
    assert!(receipt.lock.holder_pid > 0);
    assert_eq!(receipt.workers.runner_threads, 1);
    assert!(!receipt.host.topology.cpus.is_empty());
    assert_eq!(receipt.host.affinity.cpus(), &[0, 1, 2]);
    assert!(receipt.cells[0]
        .pairs
        .iter()
        .all(|pair| pair.baseline.cpus_observed == vec![0]));
    let records =
        ExecutionLog::validate_prefix(&fs::read(out.join(LOG_FILE)).unwrap(), "runner-contract")
            .unwrap();
    let starts = records
        .iter()
        .filter(|record| record.event == JournalEvent::CellStart)
        .count();
    let omissions = records
        .iter()
        .filter(|record| {
            record.event == JournalEvent::Omission
                && record.details["kind"] == "completed-in-prior-session"
        })
        .count();
    assert_eq!(starts, 3);
    assert_eq!(omissions, 3);
    assert!(records
        .iter()
        .any(|record| record.event == JournalEvent::LockHold));
}

/// One single-session timed pilot of `family`'s only cell, followed by
/// finalization if the run succeeds. Each arm receives its fixture setting.
fn fault_pilot(
    name: &str,
    family: FamilyAddendum,
    faults: [&str; 2],
) -> (std::process::Output, Value) {
    let root = scratch(name);
    let repo = root.join("repo");
    stage_repo(&repo);
    stage_runner_producing(&repo);
    match family.protocol.version {
        1 => {}
        2 => put(
            &repo,
            PROTOCOL_DOC,
            b"# Zen 3 benchmark protocol\n\nProtocol `zen3-benchmark-protocol` version 2.\n",
        ),
        _ => stage_current(&repo),
    }
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    write_addendum(&repo, &family);
    git(&repo, &["init", "-q"]);
    let lock = root.join("bench.lock");
    fs::write(&lock, b"").unwrap();
    let workload = env!("CARGO_BIN_EXE_ab-smoke-workload");
    let arm = |passes: &str, fault: &str| {
        let mut environment = BTreeMap::from([("GF2_SMOKE_PASSES", passes)]);
        if !fault.is_empty() {
            environment.insert("GF2_SMOKE_FAULT", fault);
        }
        json!({
            "build": "conservative-portable",
            "description": format!("xor-fold {passes} pass"),
            "executable": workload,
            "arguments": [],
            "environment": environment,
            "rustflags": null,
            "tuning_profile": null
        })
    };
    let plan = json!({
        "schema": "zen3-benchmark-plan-v1",
        "campaign_id": name,
        "producing_manifest": "producing-inputs.json",
        "issue": "f547c394",
        "label": "pilot",
        "campaign_seed": 5,
        "addendum": ADDENDUM_DOC,
        "lock_path": lock,
        "wrapper": "flock",
        "timing_override": {"windows_per_execution": 2, "window_target_ms": 1},
        "arms": {"baseline": arm("2", faults[0]), "candidate": arm("1", faults[1])},
        "cells": [{"cell_id": family.cells[0].cell_id, "baseline_arm": "baseline",
            "candidate_arm": "candidate", "case": {"words": 1024, "seed": 1}, "pilot_pairs": 6}],
        "max_cells_per_session": null
    });
    let plan_path = root.join("plan.json");
    fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let stage = root.join("stage");
    let runner = env!("CARGO_BIN_EXE_benchmark-ab-runner");
    let run = Command::new("flock")
        .arg("-x")
        .arg(&lock)
        .args(["taskset", "-c", "0", runner, "run"])
        .arg(&stage)
        .arg(&plan_path)
        .current_dir(&repo)
        .output()
        .unwrap();
    if !run.status.success() {
        return (run, Value::Null);
    }
    let out = repo.join("receipts/out");
    let finalize = Command::new(runner)
        .arg("finalize")
        .arg(&stage)
        .arg(&out)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_exit(&finalize, 0);
    let summary = serde_json::from_slice(&fs::read(out.join("run-summary.json")).unwrap()).unwrap();
    (run, summary)
}

fn fault_family(cell: CellDeclaration) -> FamilyAddendum {
    let mut family = addendum(vec![cell]);
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family.effect.measurement_resolution = None;
    family.effect.resolution_evidence = None;
    family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
    family
}

fn pilot_cell() -> CellDeclaration {
    cell(
        "pilot",
        CellObjective::Improvement,
        CellRole::Exploratory,
        CoreArm::SingleCore,
    )
}

#[test]
fn a_pilot_without_effect_margins_keeps_its_interval() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "a_pilot_without_effect_margins_keeps_its_interval",
    ) {
        return;
    }
    let mut family = fault_family(pilot_cell());
    family.effect.worthwhile_speedup = None;
    let (run, summary) = fault_pilot("unresolved-margin-pilot", family, ["", ""]);
    assert_exit(&run, 0);
    let cell = &summary["cells"][0];
    assert_eq!(cell["outcome"], "pilot", "{summary}");
    assert_eq!(cell["decision"], Value::Null);
    assert_eq!(cell["interval"]["pairs"], 6, "{summary}");
    assert!(
        cell["interval"]["lower"].as_f64().unwrap() <= cell["interval"]["upper"].as_f64().unwrap()
    );
}

#[test]
fn timed_results_that_break_the_declared_execution_contract_refuse() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "timed_results_that_break_the_declared_execution_contract_refuse",
    ) {
        return;
    }
    let mut cold = pilot_cell();
    cold.cache_state = CacheState::Cold;
    cold.cold_calls = Some(64);
    let mut decoded = pilot_cell();
    decoded.decoder = Some(decoder(DecoderArmKind::MatchedAlgorithm));
    for (fault, declared, message) in [
        ("calibrate", &cold, "calibrat"),
        ("cold-calls", &cold, "cold_calls"),
        ("cache-state", &cold, "cache state"),
        ("workers", &cold, "workers"),
        ("cpus", &cold, "CPUs"),
        ("iteration-cap", &decoded, "matched-algorithm"),
        ("stopping", &decoded, "matched-algorithm"),
    ] {
        let (run, _) = fault_pilot(
            &format!("fault-{fault}"),
            fault_family(declared.clone()),
            ["", fault],
        );
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "{fault}: the run accepted the fault");
        assert!(stderr.contains(message), "{fault}: {stderr}");
    }
    let (run, summary) = fault_pilot("fault-none-cold", fault_family(cold), ["", ""]);
    assert_exit(&run, 0);
    assert_eq!(summary["cells"][0]["outcome"], "pilot");
}

#[test]
fn v1_aggregate_decoder_quality_is_classified_during_finalization() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "v1_aggregate_decoder_quality_is_classified_during_finalization",
    ) {
        return;
    }
    let mut declared = pilot_cell();
    declared.decoder = Some(decoder(DecoderArmKind::FastestQualityCompatible));
    let mut family = addendum(vec![declared]);
    family.family.purpose = FamilyPurpose::DecoderFamily;
    let fault = "aggregate-v1-interval";
    let (run, _) = fault_pilot(fault, family.clone(), ["aggregate-v1", fault]);
    assert!(
        !run.status.success(),
        "the run accepted an invalid aggregate interval"
    );
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("BER/FER intervals differ"),
        "{run:?}"
    );
    for (candidate, compatible) in [("aggregate-v1", true), ("degraded-aggregate-v1", false)] {
        let (run, summary) = fault_pilot(candidate, family.clone(), ["aggregate-v1", candidate]);
        assert_exit(&run, 0);
        assert_eq!(
            summary["cells"][0]["quality_compatible"], compatible,
            "{summary}"
        );
    }
}

#[test]
fn v2_timed_decoder_results_require_consistent_frame_quality() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "v2_timed_decoder_results_require_consistent_frame_quality",
    ) {
        return;
    }
    let mut declared = pilot_cell();
    declared.decoder = Some(decoder(DecoderArmKind::MatchedAlgorithm));
    let mut family = fault_family(declared);
    family.family.purpose = FamilyPurpose::DecoderFamily;
    family.protocol.version = 2;
    family.schema = "zen3-benchmark-addendum-v2".into();
    let (run, _) = fault_pilot("valid-v2-frame-quality", family.clone(), ["", ""]);
    assert_exit(&run, 0);
    for (fault, message) in [
        ("frame-count", "frame count differs"),
        ("bit-denominator", "bit denominator differs"),
        ("aggregate-errors", "aggregate error counts differ"),
        ("quality-interval", "BER/FER intervals differ"),
    ] {
        let (run, _) = fault_pilot(fault, family.clone(), ["", fault]);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "{fault}: the run accepted the fault");
        assert!(stderr.contains(message), "{fault}: {stderr}");
    }
}

/// A measured cell of `declared` whose every execution reports `baseline` or
/// `candidate` nanoseconds per window, one call each, claimed as the runner claims it.
fn measured_cell(
    family: &FamilyAddendum,
    declared: &CellDeclaration,
    baseline: &[u64],
    candidate: &[u64],
    quality: Option<DecoderQualityRecord>,
) -> CellRecord {
    let execution = |arm: &str, windows: &[u64]| {
        let mut values: Vec<f64> = windows.iter().map(|ns| *ns as f64).collect();
        ExecutionRecord {
            quality: None,
            calibrated: Some(true),
            arm: arm.into(),
            pid: 1,
            windows: windows
                .iter()
                .map(|ns| WindowRecord {
                    calls: 1,
                    elapsed_ns: *ns,
                })
                .collect(),
            ns_per_call: tuning_campaign_support::abtest::median(&mut values).unwrap(),
            cache_state_applied: declared.cache_state,
            workers_observed: declared.workers.declared,
            cpus_observed: vec![0],
            selected_path: None,
            conversion: None,
            elapsed_ns: 1,
        }
    };
    let seed = bootstrap_seed(5, &declared.cell_id);
    let pairs: Vec<PairRecord> = pair_orders(seed, 24)
        .into_iter()
        .enumerate()
        .map(|(index, order)| PairRecord {
            index: index as u32,
            order,
            baseline: execution("baseline", baseline),
            candidate: execution("candidate", candidate),
        })
        .collect();
    let claimed = claim(
        &pairs,
        family.margins(declared),
        SHARED_SETTINGS.bootstrap_resamples,
        0.05,
        seed,
    )
    .unwrap();
    CellRecord {
        cell_id: declared.cell_id.clone(),
        key: declared.cell_id.clone(),
        role: declared.role,
        baseline_arm: "baseline".into(),
        candidate_arm: "candidate".into(),
        core_arm: declared.core_arm,
        resolved_cpus: vec![0],
        status: CellStatus::Measured,
        unavailable_reason: None,
        pairs,
        claimed: Some(claimed),
        decoder_quality: quality,
        checkpoint_sha256: None,
    }
}

fn confirmatory_family(declared: CellDeclaration) -> FamilyAddendum {
    let mut family = addendum(vec![declared]);
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family
}

fn outcome_of(family: &FamilyAddendum, cell: &CellRecord) -> CellSummary {
    summarize_cell(
        cell,
        &OutcomeContext {
            addendum: family,
            settings: SHARED_SETTINGS,
            settings_deviation: false,
            campaign_seed: 5,
            corrected_alpha: 0.05,
        },
    )
    .unwrap()
}

#[test]
fn one_extreme_window_in_every_five_makes_a_confirmatory_cell_unstable() {
    let declared = cell(
        "confirm",
        CellObjective::Improvement,
        CellRole::Confirmatory,
        CoreArm::SingleCore,
    );
    let family = confirmatory_family(declared.clone());
    let quiet = measured_cell(&family, &declared, &[200; 5], &[100; 5], None);
    let summary = outcome_of(&family, &quiet);
    assert_eq!(summary.outcome, CellOutcome::Pass);
    assert_eq!(summary.decision, Some(Decision::Improved));
    let disturbed = measured_cell(
        &family,
        &declared,
        &[200, 200, 200, 200, 2000],
        &[100, 100, 100, 100, 1000],
        None,
    );
    assert_eq!(
        disturbed.claimed.as_ref().unwrap().decision,
        Some(Decision::Improved),
        "medians leave the speed decision unchanged"
    );
    let summary = outcome_of(&family, &disturbed);
    assert_eq!((summary.flagged_windows, summary.total_windows), (48, 240));
    assert_eq!(summary.outcome, CellOutcome::Unstable);
    assert_ne!(summary.decision, Some(Decision::Improved));
    assert!(!qualifies(&family, &[summary]));
}

fn arm_quality(decoder: &DecoderCell, frame_bit_errors: Vec<u64>) -> ArmQuality {
    let frames = frame_bit_errors.len() as u64;
    let frame_errors = frame_bit_errors.iter().filter(|e| **e != 0).count() as u64;
    let bit_errors = frame_bit_errors.iter().sum::<u64>();
    let bits = frames * decoder.code.k;
    let fer = tuning_campaign_support::abtest::wilson_interval_95(frame_errors, frames).unwrap();
    let ber = tuning_campaign_support::abtest::frame_ber_interval(
        &frame_bit_errors,
        decoder.code.k,
        0.95,
    )
    .unwrap();
    ArmQuality {
        frame_bit_errors,
        frames,
        frame_errors,
        bits,
        bit_errors,
        fer: frame_errors as f64 / frames as f64,
        fer_interval: [fer.0, fer.1],
        ber: bit_errors as f64 / bits as f64,
        ber_interval: [ber.0, ber.1],
        interval_method: "frame-hoeffding-95+fer-wilson-95".into(),
        iterations: IterationDistribution {
            mean: 1.0,
            p50: 1,
            p90: 1,
            max: 1,
        },
        memory_bytes: 0,
        latency_ns_p50: 0,
        settings: DecoderArmSettings {
            precision: decoder.precision,
            schedule: decoder.schedule,
            normalization: decoder.normalization.clone(),
            iteration_cap: decoder.iteration_cap,
            stopping: decoder.stopping.clone(),
            batch_size: decoder.batching.batch_size,
        },
    }
}

#[test]
fn a_faster_decoder_with_degraded_fer_is_not_improved() {
    let mut declared = cell(
        "decoder",
        CellObjective::Improvement,
        CellRole::Confirmatory,
        CoreArm::SingleCore,
    );
    let decoder = decoder(DecoderArmKind::FastestQualityCompatible);
    declared.decoder = Some(decoder.clone());
    let family = confirmatory_family(declared.clone());
    let frames = decoder.input.frames as usize;
    let quality = |baseline: u64, candidate: u64| DecoderQualityRecord {
        baseline: arm_quality(&decoder, vec![baseline; frames]),
        candidate: arm_quality(&decoder, vec![candidate; frames]),
    };
    let compatible = measured_cell(
        &family,
        &declared,
        &[200; 5],
        &[100; 5],
        Some(quality(1, 0)),
    );
    let summary = outcome_of(&family, &compatible);
    assert_eq!(summary.quality_compatible, Some(true));
    assert_eq!(summary.outcome, CellOutcome::Pass);
    let degraded = measured_cell(
        &family,
        &declared,
        &[200; 5],
        &[100; 5],
        Some(quality(0, 1)),
    );
    let summary = outcome_of(&family, &degraded);
    assert_eq!(summary.quality_compatible, Some(false));
    assert_eq!(summary.outcome, CellOutcome::QualityIncompatible);
    assert_ne!(summary.decision, Some(Decision::Improved));
    assert!(!qualifies(&family, &[summary]));
}

#[test]
fn runner_check_validates_a_plan_and_measures_nothing() {
    let root = scratch("runner-check");
    let repo = root.join("repo");
    stage_repo(&repo);
    stage_current(&repo);
    git(&repo, &["init", "-q"]);
    let mut family = addendum(vec![cell(
        "first",
        CellObjective::Improvement,
        CellRole::Exploratory,
        CoreArm::SingleCore,
    )]);
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
    family.effect.measurement_resolution = None;
    family.effect.resolution_evidence = None;
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    write_addendum(&repo, &family);
    // `check` reads no executable: the plan's arm names an absent one.
    let plan = check_plan();
    let plan_path = root.join("plan.json");
    fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let runner = env!("CARGO_BIN_EXE_benchmark-ab-runner");
    let check = |path: &Path| {
        Command::new(runner)
            .arg("check")
            .arg(path)
            .current_dir(&repo)
            .output()
            .unwrap()
    };

    let before: BTreeSet<PathBuf> = fs::read_dir(&repo)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let accepted = check(&plan_path);
    let stdout = String::from_utf8_lossy(&accepted.stdout);
    assert_eq!(
        accepted.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    assert!(stdout.contains(&family.family.id), "{stdout}");
    assert!(stdout.contains("1 cells"), "{stdout}");
    let after: BTreeSet<PathBuf> = fs::read_dir(&repo)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(before, after);

    // A prior pilot is descriptive configuration, not a committed input to check.
    family.effect.measurement_resolution = Some(0.01);
    family.effect.resolution_evidence = Some(ResolutionEvidence {
        receipt: "target/missing-prior-pilot/receipt.json".into(),
        sha256: "a".repeat(64),
    });
    write_addendum(&repo, &family);
    let without_pilot = check(&plan_path);
    assert!(
        without_pilot.status.success(),
        "{}",
        String::from_utf8_lossy(&without_pilot.stderr)
    );

    let mut undeclared = plan.clone();
    undeclared["cells"][0]["cell_id"] = json!("second");
    let undeclared_path = root.join("undeclared.json");
    fs::write(
        &undeclared_path,
        serde_json::to_vec_pretty(&undeclared).unwrap(),
    )
    .unwrap();
    let rejected = check(&undeclared_path);
    assert_ne!(rejected.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(stderr.contains("second"), "{stderr}");
}

fn check_plan() -> Value {
    let arm = json!({
        "build": "conservative-portable",
        "description": "fixture arm",
        "executable": "target/release/absent-arm",
        "arguments": [],
        "environment": {},
        "rustflags": null,
        "tuning_profile": null
    });
    json!({
        "schema": "zen3-benchmark-plan-v1",
        "campaign_id": "check-contract",
        "producing_manifest": "producing-inputs.json",
        "issue": "f547c394",
        "label": "pilot",
        "campaign_seed": 11,
        "addendum": ADDENDUM_DOC,
        "lock_path": "/tmp/unused.lock",
        "wrapper": "flock",
        "timing_override": null,
        "arms": {"baseline": arm, "candidate": arm},
        "cells": [{
            "cell_id": "first",
            "baseline_arm": "baseline",
            "candidate_arm": "candidate",
            "case": {"words": 4096, "seed": 1},
            "pilot_pairs": 6
        }],
        "max_cells_per_session": 1
    })
}

#[test]
fn material_host_changes_reject_resume_but_observation_time_load_memory_do_not() {
    let original = tuning_campaign_support::test_host::fixed_observation();
    let mut benign = original.clone();
    benign.observed_utc = "2026-09-08T00:00:00Z".into();
    benign.load_average = [10.0, 20.0, 30.0];
    benign.available_memory_kib /= 2;
    assert!(original.material_equivalent(&benign));
    for change in 0..8 {
        let mut changed = original.clone();
        match change {
            0 => changed.cpu_model.push_str("-changed"),
            1 => changed.os_kernel.push_str("-changed"),
            2 => {
                changed.governors.insert("cpu0".into(), "changed".into());
            }
            3 => changed.smt_active = Some(!changed.smt_active.unwrap_or(false)),
            4 => changed.topology.cpus[0].core_id += 100,
            5 => {
                changed.affinity = tuning_campaign_support::host::CpuAffinity::parse("999").unwrap()
            }
            6 => changed.hostname.push_str("-changed"),
            _ => changed.cpu_flags.push("changed".into()),
        }
        assert!(
            !original.material_equivalent(&changed),
            "material field {change}"
        );
    }
}

struct TimedCampaign {
    /// Owns the tree the paths point into.
    _root: Scratch,
    repo: PathBuf,
    lock: PathBuf,
    arm: PathBuf,
    plan: PathBuf,
    stage: PathBuf,
}

impl TimedCampaign {
    fn new(name: &str, adjust: impl FnOnce(&mut FamilyAddendum)) -> Self {
        let root = scratch(name);
        let repo = root.join("repo");
        stage_repo(&repo);
        stage_runner_producing(&repo);
        stage_current(&repo);
        let mut family = addendum(vec![
            cell(
                "first",
                CellObjective::Improvement,
                CellRole::Exploratory,
                CoreArm::SingleCore,
            ),
            cell(
                "second",
                CellObjective::NonRegression,
                CellRole::Exploratory,
                CoreArm::SingleCore,
            ),
        ]);
        family.protocol.version = PROTOCOL_VERSION;
        family.schema = ADDENDUM_SCHEMA_ID.into();
        family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
        family.effect.measurement_resolution = None;
        family.effect.resolution_evidence = None;
        adjust(&mut family);
        fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
        write_addendum(&repo, &family);
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let lock = root.join("bench.lock");
        fs::write(&lock, b"").unwrap();
        let arm = root.join("arm");
        fs::copy(env!("CARGO_BIN_EXE_ab-smoke-workload"), &arm).unwrap();
        let declared_arm = |passes: &str| {
            json!({
                "build": "conservative-portable",
                "description": format!("xor-fold {passes} pass"),
                "executable": arm,
                "arguments": [],
                "environment": {"GF2_SMOKE_PASSES": passes},
                "rustflags": null,
                "tuning_profile": null
            })
        };
        let plan = root.join("plan.json");
        fs::write(
            &plan,
            serde_json::to_vec_pretty(&json!({
                "schema": "zen3-benchmark-plan-v1",
                "campaign_id": "frozen-configuration",
                "producing_manifest": "producing-inputs.json",
                "issue": "f547c394",
                "label": "pilot",
                "campaign_seed": 5,
                "addendum": ADDENDUM_DOC,
                "lock_path": lock,
                "wrapper": "flock",
                "timing_override": {"windows_per_execution": 2, "window_target_ms": 3},
                "arms": {"baseline": declared_arm("2"), "candidate": declared_arm("1")},
                "cells": [
                    {"cell_id": "first", "baseline_arm": "baseline", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 1}, "pilot_pairs": 6},
                    {"cell_id": "second", "baseline_arm": "candidate", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 2}, "pilot_pairs": 6}
                ],
                "max_cells_per_session": 1
            }))
            .unwrap(),
        )
        .unwrap();
        let stage = root.join("stage");
        Self {
            _root: root,
            repo,
            lock,
            arm,
            plan,
            stage,
        }
    }

    fn run(&self) -> std::process::Output {
        Command::new("flock")
            .arg("-x")
            .arg(&self.lock)
            .args(["taskset", "-c", "0-2"])
            .arg(env!("CARGO_BIN_EXE_benchmark-ab-runner"))
            .arg("run")
            .arg(&self.stage)
            .arg(&self.plan)
            .current_dir(&self.repo)
            .output()
            .unwrap()
    }

    fn finalize(&self, out: &Path) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_benchmark-ab-runner"))
            .arg("finalize")
            .arg(&self.stage)
            .arg(out)
            .current_dir(&self.repo)
            .output()
            .unwrap()
    }

    fn ledger(&self) -> Vec<u8> {
        fs::read(self.repo.join("family-ledger.jsonl")).unwrap()
    }
}

fn assert_exit(output: &std::process::Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn append(path: &Path, bytes: &[u8]) {
    let mut content = fs::read(path).unwrap();
    content.extend_from_slice(bytes);
    fs::write(path, content).unwrap();
}

#[test]
fn resume_and_finalize_read_the_campaigns_frozen_configuration() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "resume_and_finalize_read_the_campaigns_frozen_configuration",
    ) {
        return;
    }
    let campaign = TimedCampaign::new("frozen-configuration", |_| {});
    assert_exit(&campaign.run(), 3);
    let frozen_protocol = fs::read(
        campaign
            .stage
            .join(CONFIGURATION_DIRECTORY)
            .join(SharedInput::Protocol.configuration_file()),
    )
    .unwrap();
    assert_eq!(
        frozen_protocol,
        fs::read(campaign.repo.join(PROTOCOL_DOC)).unwrap()
    );

    append(&campaign.repo.join(PROTOCOL_DOC), b"\nEdited.\n");
    append(&campaign.repo.join(CONTRACT_DOC), b"\nEdited.\n");
    append(&campaign.repo.join("producer.rs"), b"// Edited.\n");
    assert_exit(&campaign.run(), 0);

    append(&campaign.repo.join(ADDENDUM_DOC), b" ");
    let out = campaign.repo.join("receipts/frozen-configuration");
    assert_exit(&campaign.finalize(&out), 0);

    let receipt = BenchmarkReceipt::decode(&fs::read(out.join(RECEIPT_FILE)).unwrap()).unwrap();
    assert_eq!(receipt.protocol.sha256, sha256_hex(&frozen_protocol));
}

#[test]
fn resume_refuses_a_changed_executable() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "resume_refuses_a_changed_executable",
    ) {
        return;
    }
    let campaign = TimedCampaign::new("changed-executable", |_| {});
    assert_exit(&campaign.run(), 3);
    append(&campaign.arm, b"\0");
    let resumed = campaign.run();
    assert_ne!(resumed.status.code(), Some(0));
    assert_ne!(resumed.status.code(), Some(3));
}

#[test]
fn resume_after_the_ledger_lost_the_campaign_refuses_without_appending() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "resume_after_the_ledger_lost_the_campaign_refuses_without_appending",
    ) {
        return;
    }
    let campaign = TimedCampaign::new("lost-ledger", |_| {});
    assert_exit(&campaign.run(), 3);
    assert!(!campaign.ledger().is_empty());
    fs::write(campaign.repo.join("family-ledger.jsonl"), b"").unwrap();
    let resumed = campaign.run();
    assert_exit(&resumed, 1);
    assert!(
        String::from_utf8_lossy(&resumed.stderr).contains("lost this campaign"),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(campaign.ledger().is_empty(), "the refusal appended");
}

const INTERRUPTED_CAMPAIGN: &str = "interrupted-campaign";

/// Candidate arm of the interrupted campaign. It counts candidate executions
/// and, while `$STALL` exists, blocks the ninth one: pair 2 of cell `second`,
/// after that cell's first two pairs completed. Every other execution runs the
/// smoke workload.
const STALLING_CANDIDATE: &str = r#"n=$(( $(cat "$COUNTER" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$COUNTER"
if [ "$n" -eq 9 ] && [ -e "$STALL" ]; then
  echo "$$" > "$STALLED.tmp" && mv "$STALLED.tmp" "$STALLED"
  exec sleep 600
fi
exec "$WORKLOAD""#;

/// A finalized receipt directory and its execution log.
struct InterruptedCampaign {
    /// Owns the tree `out` points into.
    _root: Scratch,
    out: PathBuf,
    records: Vec<JournalRecord>,
}

fn record_key(record: &JournalRecord) -> Option<&str> {
    record.case.as_ref()?.get("key")?.as_str()
}

fn kill_group(group: u32) {
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_raw(group as i32).unwrap(),
        rustix::process::Signal::KILL,
    );
}

/// Runs a three-cell pilot through the runner, kills its first session inside
/// cell `second` as an operator stop would, resumes it under the same plan and
/// stage, and finalizes the receipt.
fn interrupted_campaign(name: &str) -> InterruptedCampaign {
    let root = scratch(name);
    let repo = root.join("repo");
    stage_repo(&repo);
    stage_runner_producing(&repo);
    let ids = ["first", "second", "third"];
    let mut family = addendum(
        ids.iter()
            .map(|id| {
                // Fixed-call cold windows skip calibration and keep the test short.
                CellDeclaration {
                    cache_state: CacheState::Cold,
                    cold_calls: Some(100),
                    ..cell(
                        id,
                        CellObjective::Improvement,
                        CellRole::Exploratory,
                        CoreArm::SingleCore,
                    )
                }
            })
            .collect(),
    );
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
    // Without margins the pilot cells carry no claim, so an edited sample is
    // judged by its journal provenance alone.
    family.effect.equivalence_margin = None;
    family.effect.measurement_resolution = None;
    family.effect.resolution_evidence = None;
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    stage_current(&repo);
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    write_addendum(&repo, &family);
    git(&repo, &["init", "-q"]);
    let lock = root.join("bench.lock");
    fs::write(&lock, b"").unwrap();
    let stall = root.join("stall");
    let stalled = root.join("stalled");
    fs::write(&stall, b"").unwrap();
    let workload = env!("CARGO_BIN_EXE_ab-smoke-workload");
    let plan = json!({
        "schema": "zen3-benchmark-plan-v1",
        "campaign_id": INTERRUPTED_CAMPAIGN,
        "producing_manifest": "producing-inputs.json",
        "issue": "f547c394",
        "label": "pilot",
        "campaign_seed": 11,
        "addendum": ADDENDUM_DOC,
        "lock_path": lock,
        "wrapper": "flock",
        "timing_override": {"windows_per_execution": 2, "window_target_ms": 3},
        "arms": {
            "baseline": {
                "build": "conservative-portable",
                "description": "xor-fold 2 pass",
                "executable": workload,
                "arguments": [],
                "environment": {"GF2_SMOKE_PASSES": "2"},
                "rustflags": null,
                "tuning_profile": null
            },
            "candidate": {
                "build": "conservative-portable",
                "description": "xor-fold 1 pass behind a stall switch",
                "executable": "/bin/sh",
                "arguments": ["-c", STALLING_CANDIDATE],
                "environment": {
                    "GF2_SMOKE_PASSES": "1",
                    "WORKLOAD": workload,
                    "COUNTER": root.join("candidate-executions"),
                    "STALL": stall,
                    "STALLED": stalled
                },
                "rustflags": null,
                "tuning_profile": null
            }
        },
        "cells": ids.iter().enumerate().map(|(index, id)| json!({
            "cell_id": id,
            "baseline_arm": "baseline",
            "candidate_arm": "candidate",
            "case": {"words": 4096, "seed": index + 1},
            "pilot_pairs": 6
        })).collect::<Vec<_>>(),
        "max_cells_per_session": null
    });
    let plan_path = root.join("plan.json");
    fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let stage = root.join("stage");
    let runner = env!("CARGO_BIN_EXE_benchmark-ab-runner");
    let session = || {
        let mut command = Command::new("flock");
        command
            .arg("-x")
            .arg(&lock)
            .args(["taskset", "-c", "0-2", runner, "run"])
            .arg(&stage)
            .arg(&plan_path)
            .current_dir(&repo);
        command
    };
    // The first session gets its own process group, so killing that group
    // stops the lock wrapper and the runner together, mid-cell.
    let mut first = session()
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait until the runner has journaled the stalled child's spawn: from then
    // on it only waits for that child, so the kill lands between records.
    let spawn_journaled = |pid: u32| {
        fs::read_to_string(stage.join(LOG_FILE))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<JournalRecord>(line).ok())
            .any(|record| {
                record.event == JournalEvent::ChildSpawn
                    && record.details["pid"].as_u64() == Some(u64::from(pid))
            })
    };
    // Nextest bounds the wait if the runner never journals the spawn.
    let stalled_child = loop {
        let pid = fs::read_to_string(&stalled)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok());
        if let Some(pid) = pid {
            if spawn_journaled(pid) {
                break pid;
            }
            rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid as i32).unwrap())
                .expect("the stalled candidate exited before the runner journaled its spawn");
        }
        if let Some(status) = first.try_wait().unwrap() {
            panic!(
                "the first session exited ({status}) before {}",
                if pid.is_some() {
                    "the runner journaled the stalled candidate's spawn"
                } else {
                    "the candidate wrote its stalled PID"
                }
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    kill_group(first.id());
    // The runner starts every arm in its own process group.
    kill_group(stalled_child);
    first.wait().unwrap();
    fs::remove_file(&stall).unwrap();
    let resumed = session().output().unwrap();
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let out = repo.join("receipts/interrupted");
    let finalize = Command::new(runner)
        .arg("finalize")
        .arg(&stage)
        .arg(&out)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        finalize.status.success(),
        "{}",
        String::from_utf8_lossy(&finalize.stderr)
    );
    let records =
        ExecutionLog::validate_prefix(&fs::read(out.join(LOG_FILE)).unwrap(), INTERRUPTED_CAMPAIGN)
            .unwrap();
    InterruptedCampaign {
        _root: root,
        out,
        records,
    }
}

/// Sequences of the `cell-start` records of one cell.
fn cell_starts(records: &[JournalRecord], key: &str) -> Vec<u64> {
    records
        .iter()
        .filter(|record| record.event == JournalEvent::CellStart && record_key(record) == Some(key))
        .map(|record| record.sequence)
        .collect()
}

#[test]
fn runner_restarts_an_interrupted_cell_and_discards_abandoned_samples() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "runner_restarts_an_interrupted_cell_and_discards_abandoned_samples",
    ) {
        return;
    }
    let campaign = interrupted_campaign("interrupted-accepted");
    let records = &campaign.records;
    assert_eq!(cell_starts(records, "first").len(), 1);
    assert_eq!(cell_starts(records, "third").len(), 1);
    let second = cell_starts(records, "second");
    assert_eq!(second.len(), 2, "only the interrupted cell starts again");
    let interrupted = records
        .iter()
        .find(|record| record.event == JournalEvent::Interrupted)
        .unwrap();
    assert_eq!(interrupted.details["cause"], "missing-terminal-record");
    let abandoned: Vec<_> = records
        .iter()
        .filter(|record| record.event == JournalEvent::CellAbandoned)
        .collect();
    assert_eq!(abandoned.len(), 1);
    assert_eq!(record_key(abandoned[0]), Some("second"));
    assert_eq!(abandoned[0].details, json!({"attempt_start": second[0]}));
    assert!(interrupted.sequence < abandoned[0].sequence && abandoned[0].sequence < second[1]);
    let spawned = |attempt: std::ops::Range<u64>| {
        records
            .iter()
            .filter(|record| {
                record.event == JournalEvent::ChildSpawn
                    && record_key(record) == Some("second")
                    && attempt.contains(&record.sequence)
            })
            .map(|record| record.details["pid"].as_u64().unwrap() as u32)
            .collect::<BTreeSet<_>>()
    };
    let abandoned_samples = records
        .iter()
        .filter(|record| {
            record.event == JournalEvent::ExecutionProgress
                && record_key(record) == Some("second")
                && (second[0]..second[1]).contains(&record.sequence)
        })
        .count();
    assert!(
        abandoned_samples >= 4,
        "two pairs completed before the stop"
    );
    let receipt =
        BenchmarkReceipt::decode(&fs::read(campaign.out.join(RECEIPT_FILE)).unwrap()).unwrap();
    let accepted: BTreeSet<u32> = receipt
        .cells
        .iter()
        .find(|cell| cell.cell_id == "second")
        .unwrap()
        .pairs
        .iter()
        .flat_map(|pair| [pair.baseline.pid, pair.candidate.pid])
        .collect();
    assert_eq!(accepted, spawned(second[1]..u64::MAX));
    assert!(accepted.is_disjoint(&spawned(second[0]..second[1])));
}

mod arm_wire {
    use super::{cell, CellObjective, CellRole, CoreArm};
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use tuning_campaign_support::arm::{ArmRequest, PairPosition, ARM_REQUEST_SCHEMA};
    use tuning_campaign_support::protocol::{CacheState, PlanArm, PlanCell, SHARED_SETTINGS};
    use tuning_campaign_support::transport;

    /// The mirror of an arm that names the position with its own enumeration
    /// and leaves the decoder opaque.
    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct TypedMirror {
        schema: String,
        cell_id: String,
        arm: String,
        role: PairPosition,
        pair: u32,
        case: Value,
        cache_state: CacheState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cold_calls: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decoder: Option<Value>,
        windows: u32,
        window_target_ms: u32,
        cpus: Vec<u32>,
        workers_declared: u32,
    }

    /// The mirror of an arm that keeps the position and the cache state as
    /// strings.
    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct StringMirror {
        schema: String,
        cell_id: String,
        arm: String,
        role: String,
        pair: u32,
        case: Value,
        cache_state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cold_calls: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decoder: Option<Value>,
        windows: u32,
        window_target_ms: u32,
        cpus: Vec<u32>,
        workers_declared: u32,
    }

    /// A mirror that names every field but declares two of them in the wrong
    /// order.
    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct ReorderedMirror {
        schema: String,
        arm: String,
        cell_id: String,
        role: String,
        pair: u32,
        case: Value,
        cache_state: String,
        windows: u32,
        window_target_ms: u32,
        cpus: Vec<u32>,
        workers_declared: u32,
    }

    /// A mirror carrying a field the runner does not send.
    #[derive(Debug, Deserialize, Serialize)]
    struct ExtraFieldMirror {
        schema: String,
        cell_id: String,
        arm: String,
        role: String,
        pair: u32,
        case: Value,
        cache_state: String,
        windows: u32,
        window_target_ms: u32,
        cpus: Vec<u32>,
        workers_declared: u32,
        #[serde(default)]
        repetitions: u32,
    }

    /// A mirror that spells an absent optional field `null`.
    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct NullOptionalMirror {
        schema: String,
        cell_id: String,
        arm: String,
        role: String,
        pair: u32,
        case: Value,
        cache_state: String,
        #[serde(default)]
        cold_calls: Option<u64>,
        #[serde(default)]
        decoder: Option<Value>,
        windows: u32,
        window_target_ms: u32,
        cpus: Vec<u32>,
        workers_declared: u32,
    }

    fn plan_cell() -> PlanCell {
        PlanCell {
            cell_id: "first".to_owned(),
            baseline_arm: "baseline".to_owned(),
            candidate_arm: "candidate".to_owned(),
            case: json!({"seed": 1, "words": 4096}),
            pilot_pairs: None,
        }
    }

    #[test]
    fn child_environment_overrides_inherited_variables_and_ends_with_the_sentinel() {
        let arm: PlanArm = serde_json::from_value(json!({
            "build": "native", "description": "arm", "executable": "arm", "arguments": [],
            "environment": {"DECLARED": "1", "PATH": "declared", "GF2_TUNING_FRESH_CASE": "x"},
            "rustflags": null, "tuning_profile": null
        }))
        .expect("a plan arm");
        let environment = tuning_campaign_support::arm::child_environment(&arm);
        assert_eq!(environment["DECLARED"], "1");
        assert_eq!(environment["PATH"], "declared");
        assert_eq!(
            environment[tuning_campaign_support::transport::FRESH_CASE_VAR],
            tuning_campaign_support::transport::FRESH_CASE_VALUE
        );
        assert!(environment.keys().all(|name| name == "DECLARED"
            || name == tuning_campaign_support::transport::FRESH_CASE_VAR
            || tuning_campaign_support::arm::INHERITED_ENVIRONMENT.contains(&name.as_str())));
    }

    #[test]
    fn arm_mirrors_round_trip_the_runners_validation_request() {
        let declared = cell(
            "first",
            CellObjective::Improvement,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        );
        let request = ArmRequest::validation(&plan_cell(), &declared, "baseline");
        assert_eq!(request.schema, ARM_REQUEST_SCHEMA);
        assert_eq!(request.role, PairPosition::Validation);
        assert_eq!((request.windows, request.window_target_ms), (0, 0));
        let bytes = transport::encode_case(&request).expect("the runner's encoder");
        assert!(
            !bytes.contains("cold_calls") && !bytes.contains("decoder"),
            "{bytes}"
        );

        let typed: TypedMirror = transport::decode_case(&bytes).expect("the arm-common mirror");
        assert_eq!(typed.role, PairPosition::Validation);
        assert_eq!(transport::encode_case(&typed).expect("re-encodes"), bytes);
        let loose: StringMirror = transport::decode_case(&bytes).expect("the string mirror");
        assert_eq!(loose.role, "validation");
        assert_eq!(transport::encode_case(&loose).expect("re-encodes"), bytes);

        for reason in [
            transport::decode_case::<ReorderedMirror>(&bytes).expect_err("field order"),
            transport::decode_case::<ExtraFieldMirror>(&bytes).expect_err("field set"),
            transport::decode_case::<NullOptionalMirror>(&bytes).expect_err("null optional"),
        ] {
            assert!(reason.contains("canonical"), "{reason}");
        }
    }

    #[test]
    fn a_timed_request_takes_a_pair_side_and_refuses_the_validation_position() {
        let declared = cell(
            "first",
            CellObjective::Improvement,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        );
        for (position, spelling) in [
            (PairPosition::Baseline, "baseline"),
            (PairPosition::Candidate, "candidate"),
        ] {
            let request = ArmRequest::timed(
                &plan_cell(),
                &declared,
                "baseline",
                position,
                3,
                vec![0],
                &SHARED_SETTINGS,
            )
            .expect("a pair side is a timed position");
            assert_eq!(request.windows, SHARED_SETTINGS.windows_per_execution);
            assert_eq!(request.window_target_ms, SHARED_SETTINGS.window_target_ms);
            assert_eq!(request.pair, 3);
            let bytes = transport::encode_case(&request).expect("the runner's encoder");
            assert!(
                bytes.contains(&format!("\"role\":\"{spelling}\"")),
                "{bytes}"
            );
        }
        let refused = ArmRequest::timed(
            &plan_cell(),
            &declared,
            "baseline",
            PairPosition::Validation,
            0,
            vec![0],
            &SHARED_SETTINGS,
        )
        .expect_err("a campaign execution cannot take the validation position");
        assert!(refused.contains("validation"), "{refused}");
    }
}

#[test]
fn staged_smoke_pauses_resumes_reexports_and_finalize_refuses_the_stage() {
    if tuning_campaign_support::test_host::governors_unobservable(
        "staged_smoke_pauses_resumes_reexports_and_finalize_refuses_the_stage",
    ) {
        return;
    }
    use std::io::Write as _;
    use tuning_campaign_support::arm::{PairPosition, SmokeRecord};
    let root = scratch("staged-smoke");
    let repo = root.join("repo");
    stage_repo(&repo);
    stage_runner_producing(&repo);
    let mut family = addendum(vec![
        cell(
            "first",
            CellObjective::Improvement,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        ),
        cell(
            "second",
            CellObjective::NonRegression,
            CellRole::Exploratory,
            CoreArm::SingleCore,
        ),
    ]);
    family.protocol.version = PROTOCOL_VERSION;
    family.schema = ADDENDUM_SCHEMA_ID.into();
    family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
    family.effect.measurement_resolution = None;
    family.effect.resolution_evidence = None;
    fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
    stage_current(&repo);
    write_addendum(&repo, &family);
    git(&repo, &["init", "-q"]);
    let lock = root.join("absent.lock");
    let workload = env!("CARGO_BIN_EXE_ab-smoke-workload");
    let arm = |passes: &str| {
        json!({
            "build": "conservative-portable",
            "description": format!("xor-fold {passes} pass"),
            "executable": workload,
            "arguments": [],
            "environment": {"GF2_SMOKE_PASSES": passes},
            "rustflags": null,
            "tuning_profile": null
        })
    };
    let plan = json!({
        "schema": "zen3-benchmark-plan-v1",
        "campaign_id": "smoke-stage",
        "producing_manifest": "producing-inputs.json",
        "issue": "f547c394",
        "label": "smoke",
        "campaign_seed": 11,
        "addendum": ADDENDUM_DOC,
        "lock_path": lock,
        "wrapper": "flock",
        "timing_override": null,
        "arms": {"baseline": arm("2"), "candidate": arm("1")},
        "cells": [
            {"cell_id": "first", "baseline_arm": "baseline", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 1}, "pilot_pairs": 6},
            {"cell_id": "second", "baseline_arm": "baseline", "candidate_arm": "candidate", "case": {"words": 4096, "seed": 2}, "pilot_pairs": 6}
        ],
        "max_cells_per_session": 1
    });
    let plan_path = root.join("plan.json");
    fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let stage = root.join("stage");
    let record = root.join("record.json");
    let runner = env!("CARGO_BIN_EXE_benchmark-ab-runner");
    let smoke = || {
        Command::new(runner)
            .args(["smoke"])
            .arg(&plan_path)
            .arg("--stage")
            .arg(&stage)
            .arg("--record")
            .arg(&record)
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    let journal = || -> Vec<JournalRecord> {
        ExecutionLog::validate_prefix(&fs::read(stage.join(LOG_FILE)).unwrap(), "smoke-stage")
            .unwrap()
    };
    let cells_of = |records: &[JournalRecord], event: JournalEvent| -> Vec<String> {
        records
            .iter()
            .filter(|record| record.event == event)
            .map(|record| {
                record.case.as_ref().unwrap()["cell_id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };

    let first = smoke();
    assert_eq!(
        first.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let paused = journal();
    assert_eq!(cells_of(&paused, JournalEvent::CellStart), ["first"]);
    assert_eq!(cells_of(&paused, JournalEvent::CellComplete), ["first"]);
    assert_eq!(paused.last().unwrap().event, JournalEvent::Paused);
    assert!(!record.exists(), "a paused staged smoke wrote its record");

    // An append the interruption tore off is recovered by the resume.
    let mut torn = fs::OpenOptions::new()
        .append(true)
        .open(stage.join(LOG_FILE))
        .unwrap();
    torn.write_all(b"{\"schema\":\"tuning-campaign-jou")
        .unwrap();
    drop(torn);
    let second = smoke();
    assert_eq!(
        second.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let complete = journal();
    assert_eq!(
        cells_of(&complete, JournalEvent::CellStart),
        ["first", "second"]
    );
    assert_eq!(complete.last().unwrap().event, JournalEvent::Complete);
    assert_eq!(
        complete
            .iter()
            .filter(|record| record.event == JournalEvent::ChildSpawn)
            .count(),
        4
    );

    for entry in &complete {
        assert!(
            !matches!(
                entry.event,
                JournalEvent::ExecutionProgress
                    | JournalEvent::WindowProgress
                    | JournalEvent::LockHold
            ),
            "{entry:?}"
        );
        assert!(entry.details.get("ns_per_call").is_none(), "{entry:?}");
        if let Some(windows) = entry.details.get("windows") {
            assert_eq!(windows, &json!(0), "{entry:?}");
        }
    }
    assert!(!lock.exists(), "the staged smoke created the plan's lock");
    assert!(
        fs::read(repo.join("family-ledger.jsonl"))
            .unwrap()
            .is_empty(),
        "the staged smoke reserved a ledger attempt"
    );
    assert!(!stage.join(RECEIPT_FILE).exists());

    let written: SmokeRecord = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(
        written
            .cells
            .iter()
            .map(|cell| cell.cell_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(written
        .cells
        .iter()
        .flat_map(|cell| &cell.arms)
        .all(|arm| arm.windows == 0 && arm.role == PairPosition::Validation));

    // A complete stage exports its record again from its checkpoints, dispatching nothing.
    let exported = fs::read(&record).unwrap();
    let log = fs::read(stage.join(LOG_FILE)).unwrap();
    fs::write(&record, &exported[..exported.len() / 2]).unwrap();
    let third = smoke();
    assert_eq!(
        third.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&third.stderr)
    );
    assert_eq!(fs::read(&record).unwrap(), exported);
    assert_eq!(fs::read(stage.join(LOG_FILE)).unwrap(), log);

    let mut changed = plan.clone();
    changed["campaign_seed"] = json!(12);
    fs::write(&plan_path, serde_json::to_vec_pretty(&changed).unwrap()).unwrap();
    let other = smoke();
    assert!(!other.status.success());
    assert!(
        String::from_utf8_lossy(&other.stderr).contains("another plan"),
        "{}",
        String::from_utf8_lossy(&other.stderr)
    );

    let refused = Command::new(runner)
        .args(["finalize"])
        .arg(&stage)
        .arg(root.join("out"))
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert!(reason.contains("is a non-timed smoke stage"), "{reason}");
    assert!(!root.join("out").exists());
}

mod arm_smoke {
    use super::{
        addendum, cell, git, scratch, write_addendum, CellObjective, CellRole, CoreArm,
        ADDENDUM_SCHEMA_ID, PROTOCOL_VERSION,
    };
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use tuning_campaign_support::arm::{PairPosition, SmokeRecord, SMOKE_RECORD_SCHEMA};
    use tuning_campaign_support::protocol::{sha256_hex, CacheState};
    use tuning_campaign_support::scratch::Scratch;

    const ADDENDUM: &str = super::ADDENDUM_DOC;
    const CELLS: [&str; 2] = ["first", "second"];

    /// A conforming arm: the crate's own synthetic workload, which serves the
    /// validation position with one untimed dispatch. Under coverage the arm
    /// declares the profiler's output path, since the runner passes a child
    /// only declared variables and an instrumented child otherwise writes its
    /// profile into its working directory, the fixture repository.
    fn conforming(passes: &str) -> Value {
        let mut environment = json!({"GF2_SMOKE_PASSES": passes});
        if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
            environment["LLVM_PROFILE_FILE"] = profile.into();
        }
        json!({
            "build": "conservative-portable",
            "description": format!("xor-fold {passes} pass"),
            "executable": env!("CARGO_BIN_EXE_ab-smoke-workload"),
            "arguments": [],
            "environment": environment,
            "rustflags": null,
            "tuning_profile": null
        })
    }

    /// An arm whose whole behavior is the shell script `body`, so a test fixes
    /// exactly what the child writes on its standard output.
    fn scripted(description: &str, body: &str) -> Value {
        json!({
            "build": "conservative-portable",
            "description": description,
            "executable": "/bin/sh",
            "arguments": ["-c", body],
            "environment": {},
            "rustflags": null,
            "tuning_profile": null
        })
    }

    /// A plan over two warm cells, the conforming baseline and `candidate`.
    struct Fixture {
        _root: Scratch,
        repo: PathBuf,
        plan: PathBuf,
        record: PathBuf,
        lock: PathBuf,
    }

    fn fixture(name: &str, candidate: Value, cell_ids: [&str; 2]) -> Fixture {
        let root = scratch(name);
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(Path::new(ADDENDUM).parent().unwrap())).unwrap();
        let mut family = addendum(
            CELLS
                .iter()
                .map(|id| {
                    cell(
                        id,
                        CellObjective::Improvement,
                        CellRole::Exploratory,
                        CoreArm::SingleCore,
                    )
                })
                .collect(),
        );
        family.protocol.version = PROTOCOL_VERSION;
        family.schema = ADDENDUM_SCHEMA_ID.into();
        family.family_wise.ledger_path = Some("family-ledger.jsonl".into());
        fs::write(repo.join("family-ledger.jsonl"), b"").unwrap();
        write_addendum(&repo, &family);
        git(&repo, &["init", "-q"]);
        let lock = root.join("absent.lock");
        let plan = json!({
            "schema": "zen3-benchmark-plan-v1",
            "campaign_id": "smoke-contract",
            "producing_manifest": "producing-inputs.json",
            "issue": "f547c394",
            "label": "smoke",
            "campaign_seed": 13,
            "addendum": ADDENDUM,
            "lock_path": lock,
            "wrapper": "flock",
            "timing_override": null,
            "arms": {"baseline": conforming("2"), "candidate": candidate},
            "cells": cell_ids.iter().enumerate().map(|(index, id)| json!({
                "cell_id": id,
                "baseline_arm": "baseline",
                "candidate_arm": "candidate",
                "case": {"words": 4096, "seed": index + 1},
                "pilot_pairs": 6
            })).collect::<Vec<_>>(),
            "max_cells_per_session": null
        });
        let plan_path = root.join("plan.json");
        fs::write(&plan_path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
        Fixture {
            repo,
            plan: plan_path,
            record: root.join("record.json"),
            lock,
            _root: root,
        }
    }

    impl Fixture {
        /// Runs the smoke subcommand from the repository root, as a harness does.
        fn smoke(&self, record: Option<&Path>) -> Output {
            let mut command = Command::new(env!("CARGO_BIN_EXE_benchmark-ab-runner"));
            command.arg("smoke").arg(&self.plan);
            if let Some(path) = record {
                command.arg("--record").arg(path);
            }
            command.current_dir(&self.repo).output().unwrap()
        }

        /// Every file in the repository, outside source control's own tree.
        fn tree(&self) -> Vec<String> {
            let mut paths = Vec::new();
            walk(&self.repo, &self.repo, &mut paths);
            paths.sort();
            paths
        }
    }

    fn walk(root: &Path, dir: &Path, paths: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if relative == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, paths);
            } else {
                paths.push(relative);
            }
        }
    }

    fn failure(output: &Output) -> String {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn smoke_drives_every_arm_untimed_and_reproduces_its_record() {
        let fixture = fixture("smoke-conforming", conforming("1"), CELLS);
        let before = fixture.tree();
        let first = fixture.smoke(Some(&fixture.record));
        assert_eq!(
            first.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        let stdout = String::from_utf8_lossy(&first.stdout);
        assert!(
            stdout.contains("4 validation dispatches over 2 cells, 0 timing windows"),
            "{stdout}"
        );
        let bytes = fs::read(&fixture.record).unwrap();
        let record: SmokeRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(record.schema, SMOKE_RECORD_SCHEMA);
        assert_eq!(record.campaign_id, "smoke-contract");
        assert_eq!(record.issue, "f547c394");
        assert_eq!(record.family, "fixture-family");
        assert_eq!(record.addendum, ADDENDUM);
        assert_eq!(
            record.addendum_sha256,
            sha256_hex(&fs::read(fixture.repo.join(ADDENDUM)).unwrap())
        );
        assert_eq!(
            record.plan_sha256,
            sha256_hex(&fs::read(&fixture.plan).unwrap())
        );
        let workload = sha256_hex(&fs::read(env!("CARGO_BIN_EXE_ab-smoke-workload")).unwrap());
        assert_eq!(
            record
                .cells
                .iter()
                .map(|cell| cell.cell_id.as_str())
                .collect::<Vec<_>>(),
            CELLS
        );
        for cell in &record.cells {
            assert_eq!(cell.cache_state, CacheState::Warm);
            assert_eq!(
                cell.arms
                    .iter()
                    .map(|arm| arm.arm.as_str())
                    .collect::<Vec<_>>(),
                ["baseline", "candidate"]
            );
            for arm in &cell.arms {
                assert_eq!(arm.role, PairPosition::Validation);
                assert_eq!(arm.windows, 0);
                assert_eq!(arm.executable_sha256, workload);
                assert_eq!(arm.cache_state_declared, CacheState::Warm);
                assert_eq!(arm.cache_state_applied, CacheState::Warm);
                assert_eq!(arm.selected_path, "xor-fold-scalar");
            }
        }
        assert_eq!(
            fixture.tree(),
            before,
            "the smoke wrote inside the repository"
        );
        assert!(!fixture.lock.exists(), "the smoke created the plan's lock");
        assert!(fs::read(fixture.repo.join("family-ledger.jsonl"))
            .unwrap()
            .is_empty());

        let again = fixture._root.join("record-again.json");
        assert!(fixture.smoke(Some(&again)).status.success());
        assert_eq!(fs::read(&again).unwrap(), bytes);
    }

    #[test]
    fn smoke_fails_an_arm_that_reports_a_timing_window() {
        const TIMED: &str = r#"cat >/dev/null
printf 'GF2_TUNING_RESULT={"schema":"zen3-benchmark-arm-result-v1","windows":[{"calls":8,"elapsed_ns":9}],"cache_state_applied":"warm","workers_observed":1,"cpus_observed":[0],"selected_path":"scripted","conversion":null,"quality":null}\n'"#;
        let fixture = fixture("smoke-window", scripted("times a window", TIMED), CELLS);
        let reason = failure(&fixture.smoke(Some(&fixture.record)));
        assert!(
            reason.contains("cell first arm candidate")
                && reason.contains("1 timing windows")
                && reason.contains("measures none"),
            "{reason}"
        );
        assert!(!fixture.record.exists());
    }

    #[test]
    fn smoke_fails_an_arm_that_writes_no_result_line() {
        let fixture = fixture(
            "smoke-silent",
            scripted("writes nothing", "cat >/dev/null"),
            CELLS,
        );
        let reason = failure(&fixture.smoke(None));
        assert!(
            reason.contains("cell first arm candidate") && reason.contains("0 lines"),
            "{reason}"
        );
    }

    #[test]
    fn smoke_fails_a_malformed_result_line() {
        const MALFORMED: &str = r#"cat >/dev/null
printf 'GF2_TUNING_RESULT={"schema":"zen3-benchmark-arm-result-v1","windows":[]\n'"#;
        let fixture = fixture(
            "smoke-malformed",
            scripted("truncates its line", MALFORMED),
            CELLS,
        );
        let reason = failure(&fixture.smoke(None));
        assert!(
            reason.contains("cell first arm candidate") && reason.contains("child result"),
            "{reason}"
        );
    }

    #[test]
    fn smoke_fails_a_plan_cell_the_addendum_does_not_declare() {
        let fixture = fixture("smoke-undeclared", conforming("1"), ["first", "undeclared"]);
        let reason = failure(&fixture.smoke(None));
        assert!(
            reason.contains("plan invalid") && reason.contains("\"undeclared\""),
            "{reason}"
        );
    }
}

#[test]
fn compiled_facts_name_at_most_one_gf2_level() {
    assert_eq!(
        BuildIdentity::compiled(false, false),
        Some(BuildIdentity::ConservativePortable)
    );
    assert_eq!(
        BuildIdentity::compiled(true, false),
        Some(BuildIdentity::TunedPortable)
    );
    assert_eq!(
        BuildIdentity::compiled(true, true),
        Some(BuildIdentity::Native)
    );
    assert_eq!(BuildIdentity::compiled(false, true), None);
}

#[test]
fn protocol_document_matches_shared_settings() {
    let text = String::from_utf8(
        live(
            SharedInput::Protocol,
            &SharedInput::protocol_identity(PROTOCOL_VERSION),
        )
        .1,
    )
    .unwrap();
    assert!(text.contains(&format!("`{PROTOCOL_ID}` version {PROTOCOL_VERSION}")));
    let mut found = BTreeMap::new();
    for line in text.lines() {
        let columns: Vec<&str> = line.split('|').map(str::trim).collect();
        if columns.len() >= 4 && columns[1].starts_with('`') && columns[1].ends_with('`') {
            found.insert(
                columns[1].trim_matches('`').to_owned(),
                columns[2].trim_matches('`').to_owned(),
            );
        }
    }
    for (name, value, _) in SHARED_SETTINGS.table() {
        assert_eq!(found.get(name), Some(&value), "protocol.md row for {name}");
    }
}

fn cold_execution(declared: &CellDeclaration, calibrated: bool) -> ExecutionRecord {
    ExecutionRecord {
        quality: None,
        calibrated: Some(calibrated),
        arm: "baseline".into(),
        pid: 1,
        windows: vec![WindowRecord {
            calls: 7,
            elapsed_ns: 1,
        }],
        ns_per_call: 1.0,
        cache_state_applied: declared.cache_state,
        workers_observed: declared.workers.declared,
        cpus_observed: vec![0],
        selected_path: None,
        conversion: None,
        elapsed_ns: 1,
    }
}

#[test]
fn cold_execution_requirements_start_at_the_frozen_protocol_version() {
    let mut declared = cell(
        "cold",
        CellObjective::Improvement,
        CellRole::Confirmatory,
        CoreArm::SingleCore,
    );
    declared.cache_state = CacheState::Cold;
    let calibrated = cold_execution(&declared, true);
    assert_eq!(declared.cache_state, CacheState::Cold);
    // Version 1 cold cells calibrate and declare no `cold_calls`.
    assert_eq!(
        validate_timed_execution(&calibrated, &declared, &[0], 1),
        Ok(())
    );
    assert!(
        validate_timed_execution(&calibrated, &declared, &[0], FROZEN_PROTOCOL_VERSION)
            .unwrap_err()
            .contains("calibrated")
    );
    declared.cold_calls = Some(7);
    let frozen = cold_execution(&declared, false);
    assert_eq!(
        validate_timed_execution(&frozen, &declared, &[0], FROZEN_PROTOCOL_VERSION),
        Ok(())
    );
    // The cache-state check holds for every version.
    let mut warm = cold_execution(&declared, true);
    warm.cache_state_applied = CacheState::Warm;
    assert!(validate_timed_execution(&warm, &declared, &[0], 1).is_err());
}

#[test]
fn committed_version_one_addendum_cold_cells_pass_execution_validation() {
    let path = repository_root()
        .unwrap()
        .join("dev/tools/tuning-campaign-support")
        .join("config")
        .join("addendum-popcount-5ff212e5.json");
    let family = FamilyAddendum::decode(&fs::read(path).unwrap()).unwrap();
    assert_eq!(family.protocol.version, 1);
    let cold: Vec<_> = family
        .cells
        .iter()
        .filter(|declared| declared.cache_state == CacheState::Cold)
        .collect();
    assert!(!cold.is_empty());
    for declared in cold {
        let execution = cold_execution(declared, true);
        assert_eq!(
            validate_timed_execution(&execution, declared, &[0], family.protocol.version),
            Ok(()),
            "{}",
            declared.cell_id
        );
    }
}

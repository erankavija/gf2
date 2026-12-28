use super::*;

#[test]
fn paired_order_and_median() {
    assert_eq!(rotation(3, 0), vec![0, 1, 2]);
    assert_eq!(rotation(3, 1), vec![1, 2, 0]);
    assert_eq!(rotation(3, 2), vec![2, 0, 1]);
    assert_eq!(median(&[90., 1., 4., 7., 3.]), 4.);
}

use std::os::unix::fs::PermissionsExt;

use crate::{run_cell, write_fixture, Field, Regime};

pub(super) struct Harness {
    pub(super) root: tempfile::TempDir,
    pub(super) cell: Cell,
    pub(super) fixture: PathBuf,
    pub(super) template: PathBuf,
    identity: Identity,
    log: ExecutionLog,
    pub(super) cpus: CpuSet,
    /// A failed reference fails the unit of a window only.
    mode: Mode,
}
impl Harness {
    pub(super) fn new(operation: Operation) -> Self {
        Self::for_field(operation, Field::F7D2)
    }

    fn for_field(operation: Operation, field: Field) -> Self {
        let root = tempfile::tempdir().unwrap();
        let cell = Cell {
            field,
            operation,
            rows: 4,
            cols: 4,
            regime: match operation {
                Operation::Ple => Regime::Rank(2),
                Operation::SparseRref | Operation::SparseMatvec | Operation::SparseMatmat => {
                    Regime::RowWeight(2)
                }
                _ => Regime::DenseRandom,
            },
        };
        let fixture = root.path().join("fixture");
        let template = root.path().join("template");
        write_fixture(cell, &fixture).unwrap();
        run_cell(cell, &fixture, &template, Some(1), Duration::ZERO).unwrap();
        let run = RunRecord::observe(
            &RepositoryRoot::containing(Path::new(".")).unwrap(),
            Sha256Digest::of(b"config"),
            1,
            RngIdentity {
                algorithm: RngAlgorithm::SplitMix64,
                version: "test".into(),
            },
        )
        .unwrap();
        let identity = Identity {
            driver_sha256: run.identity.executable_sha256.clone(),
            gf2_sha256: Sha256Digest::of(b"gf2"),
            fixture_sha256: Sha256Digest::of(b"fixture"),
            references: BTreeMap::new(),
            configuration_sha256: run.identity.configuration_sha256,
            master_seed: 1,
            host: run.identity.host,
        };
        let log = ExecutionLog::open(&root.path().join("execution.jsonl")).unwrap();
        let cpus = CpuSet::current().unwrap();
        Self {
            root,
            cell,
            fixture,
            template,
            identity,
            log,
            cpus,
            mode: Mode::Window,
        }
    }
    pub(super) fn stub(&self, name: &str, behavior: &str, times: &[u64]) -> Variant {
        let path = self.root.path().join(format!("{name}.py"));
        let source = format!(
            r#"#!/usr/bin/env python3
import json, os, pathlib, signal, shutil, sys, time
source = pathlib.Path({template})
behavior = {behavior:?}
times = {times:?}
args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
cell = args['--cell']
counter = pathlib.Path(__file__ + '.count')
k = int(counter.read_text()) if counter.exists() else 0
counter.write_text(str(k + 1))
if behavior == 'corrupt-second': behavior = 'corrupt' if k == 1 else 'good'
if behavior == 'ineligible':
    print(json.dumps(dict(cell=cell, ineligible='unsupported field')))
    sys.exit(0)
if behavior == 'fail': sys.exit(1)
if behavior == 'exit-137': sys.exit(137)
if behavior == 'signal-kill': os.kill(os.getpid(), signal.SIGKILL)
if behavior == 'garbage':
    print('not json'); sys.exit(0)
# Use the timeout exit status to report a deadline at a fixed invocation.
if behavior == 'deadline': sys.exit(124)
if behavior == 'one-round' and k >= 2: sys.exit(124)
if behavior == 'no-round' and k >= 1: sys.exit(124)
if behavior == 'fail-timing' and k > 0: sys.exit(1)
if behavior.startswith('sleep-'):
    delays = behavior.removeprefix('sleep-').split(',')
    if k < len(delays): time.sleep(float(delays[k]))
out = pathlib.Path(args['--out'])
shutil.copytree(source, out)
if behavior in ('corrupt', 'forward-corrupt', 'broken-L', 'broken-E', 'bad-P', 'shape', 'reconstruct', 'rank'):
    if behavior == 'rank':
        p = out / 'rank.txt'
        p.write_text(str(int(p.read_text()) + 1))
    else:
        name = {{'broken-L': 'L.bin', 'broken-E': 'E.bin', 'bad-P': 'P.bin',
                 'shape': 'L.bin', 'reconstruct': 'E.bin'}}.get(behavior, 'C.bin')
        p = out / name
        b = bytearray(p.read_bytes())
        if behavior == 'shape': b.extend(bytes(16))
        elif behavior == 'broken-E': b[:] = bytes(len(b))
        elif behavior == 'bad-P': b[:8] = b[8:16]
        else:
            offset = len(b)-16 if behavior == 'reconstruct' else 0
            word = int.from_bytes(b[offset:offset+8], 'little')
            b[offset:offset+8] = ((word + 1) % 7).to_bytes(8, 'little')
        p.write_bytes(b)
ns = times[min(k, len(times)-1)]
reply = dict(cell=cell, calls=1, total_ns=ns, ns_per_call=ns)
if behavior in ('forward', 'forward-legacy', 'forward-corrupt'):
    reply['cold_ns'] = times[0]
if behavior in ('forward', 'forward-corrupt'):
    reply['cold_scope'] = 'compressed-rows'
floor = int(args['--min-sample-ms'])
if behavior in ('forward', 'forward-legacy', 'including-first-call') and floor:
    calls = (floor + ns - 1) // ns
    reply.update(calls=calls, total_ns=ns * calls * 1000000, ns_per_call=ns * 1000000)
if behavior == 'workers': reply['workers'] = 3
if behavior in ('main', 'pool-worker'): reply['calling_thread'] = behavior
print(json.dumps(reply))
"#,
            template = serde_json::to_string(&self.template).unwrap()
        );
        fs::write(&path, source).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Variant {
            name: ArmName(name.into()),
            reference: if name == "gf2" {
                None
            } else {
                Some(ArmName(name.into()))
            },
            command: vec![path.to_string_lossy().into_owned()],
            workers: Some(1),
            denominator: DenominatorKind::Native,
            unavailable: None,
            needed: name != "gf2",
        }
    }
    fn configured_variants(
        &mut self,
        gf2: Variant,
        reference: Variant,
        pairs: Option<Vec<String>>,
    ) -> Vec<Variant> {
        let name = reference.reference.clone().unwrap();
        self.identity.references.insert(
            name.clone(),
            ReferenceIdentity {
                executable: BinaryIdentity {
                    sha256: Some(Sha256Digest::of(b"present")),
                },
                libraries: vec![],
            },
        );
        let config = ArmConfig {
            name,
            command: reference.command,
            denominator: reference.denominator,
            pairs,
            budgets: None,
            rules: Vec::new(),
        };
        let mut result = variants(
            Path::new("gf2"),
            &[config],
            &self.identity,
            Budget::OneCore,
            &self.cpus,
            self.cell,
            Carrier::for_cell(self.cell),
        );
        result[0] = gf2;
        result
    }
    fn measure(&mut self, variants: Vec<Variant>) -> Unit {
        self.measure_with_deadline(variants, ChildDeadline::FromStub)
    }

    fn measure_with_deadline(&mut self, variants: Vec<Variant>, deadline: ChildDeadline) -> Unit {
        // Let concurrent wall-deadline stubs use the runner's available CPUs.
        let affinity_budget = if matches!(deadline, ChildDeadline::Wall(_)) {
            Budget::CoreSet
        } else {
            Budget::OneCore
        };
        Engine {
            previous_checks: &[],
            log: &mut self.log,
            identity: &self.identity,
            variants,
            affinity: self.cpus.affinity(affinity_budget),
            mode: self.mode,
            deadline,
            minimum_ms: 0,
        }
        .measure(self.cell, Budget::OneCore, &self.fixture, self.root.path())
        .unwrap()
    }
    fn events(&self) -> Vec<Event> {
        ExecutionLog::read(&self.root.path().join("execution.jsonl")).unwrap()
    }
}

#[test]
fn including_first_call_uses_all_rounds_despite_different_call_counts() {
    for (times, expected_ns) in [
        ([60; 5], 60_000_000.),
        ([60, 110, 50, 130, 120], 110_000_000.),
    ] {
        let mut h = Harness::new(Operation::Gemm);
        let mut gf2_times = vec![1];
        gf2_times.extend(times);
        let variants = vec![
            h.stub("gf2", "including-first-call", &gf2_times),
            h.stub("ref", "including-first-call", &[1, 150]),
        ];
        let unit = Engine {
            previous_checks: &[],
            log: &mut h.log,
            identity: &h.identity,
            variants,
            affinity: h.cpus.affinity(Budget::OneCore),
            mode: Mode::Window,
            deadline: ChildDeadline::FromStub,
            minimum_ms: 100,
        }
        .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
        .unwrap();
        assert!(unit.complete, "{unit:?}");
        assert_eq!(unit.medians_ns[&ArmName("gf2".into())], expected_ns);
        assert_eq!(unit.ratio, Some(expected_ns / 150_000_000.));
        assert_eq!(unit.denominator_arm, Some(ArmName("ref".into())));
        assert_eq!(unit.timing(), "including-first-call");
        assert_eq!(unit.first_use_arms(), ["ref"]);
        assert!(unit.first_use.is_none());
        for sample in &unit.samples {
            assert_eq!(
                sample.timing_kind,
                Some(if sample.calls == 1 {
                    TimingKind::FirstUse
                } else {
                    TimingKind::IncludingFirstCall
                })
            );
        }
    }
}

#[test]
fn forward_sparse_driver_records_and_compares_both_figures() {
    for operation in [Operation::SparseMatvec, Operation::SparseMatmat] {
        let mut h = Harness::new(operation);
        let variants = vec![
            h.stub("gf2", "forward", &[20, 60]),
            h.stub("flint", "forward", &[30, 50]),
            h.stub("ntl", "forward", &[10, 90]),
        ];
        let affinity = h.cpus.affinity(Budget::OneCore);
        let earlier = h.stub("earlier", "good", &[20]);
        let error = invoke(
            &earlier,
            h.cell,
            &h.fixture,
            &h.root.path().join("old-output"),
            0,
            &affinity,
            ChildDeadline::FromStub,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("missing first-use timing"));
        let mut unit = Engine {
            previous_checks: &[],
            log: &mut h.log,
            identity: &h.identity,
            variants,
            affinity,
            mode: Mode::Window,
            deadline: ChildDeadline::FromStub,
            minimum_ms: 100,
        }
        .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
        .unwrap();
        assert!(unit.complete, "{unit:?}");
        for sample in &unit.samples {
            assert_eq!(sample.calls, 2);
            assert_eq!(sample.timing_kind, Some(TimingKind::SteadyState));
            let (first, mean) = match sample.arm.0.as_str() {
                "gf2" => (20, 60),
                "flint" => (30, 50),
                "ntl" => (10, 90),
                arm => panic!("unexpected arm {arm}"),
            };
            assert_eq!(sample.cold_ns, Some(first));
            assert_eq!(sample.ns_per_call, f64::from(mean) * 1_000_000.);
        }
        let first = unit.first_use.as_ref().unwrap();
        assert_eq!(first.denominator_arm, Some(ArmName("ntl".into())));
        assert_eq!(first.ratio, Some(2.));
        assert_eq!(unit.denominator_arm, Some(ArmName("flint".into())));
        assert_eq!(unit.ratio, Some(1.2));
        assert_eq!(unit.timing(), "steady-state");

        let path = write_minimum_log(
            &h,
            "minimum.jsonl",
            b"one-build",
            &[(Budget::OneCore, &[("flint", 1.)])],
        );
        let events: Vec<Event> = ExecutionLog::read(&path).unwrap();
        let Event::Unit { unit: earlier } = &events[1] else {
            panic!("expected earlier unit")
        };
        assert_eq!(
            earlier.timing(),
            "gf2 first call excluded, reference first call included"
        );
        assert!(minimum::minima(std::slice::from_ref(&path))
            .unwrap()
            .is_empty());
        unit.identity = earlier.identity.clone();
        let legacy_path = write_minimum_log(&h, "legacy.jsonl", b"one-build", &[]);
        let mut legacy = unit.clone();
        for sample in &mut legacy.samples {
            sample.cold_scope = None;
            if sample.arm.0 == "flint" {
                sample.cold_ns = Some(1);
            }
        }
        legacy
            .first_use
            .as_mut()
            .unwrap()
            .medians_ns
            .insert(ArmName("flint".into()), 1.);
        ExecutionLog::open(&legacy_path)
            .unwrap()
            .append(&Event::Unit {
                unit: Box::new(legacy),
            })
            .unwrap();
        ExecutionLog::open(&path)
            .unwrap()
            .append(&Event::Unit {
                unit: Box::new(unit),
            })
            .unwrap();
        let mut output = Vec::new();
        minimum::main(
            &[
                path.to_string_lossy().into_owned(),
                legacy_path.to_string_lossy().into_owned(),
            ],
            &mut output,
        )
        .unwrap();
        let output = String::from_utf8(output).unwrap();
        let readings: Vec<_> = output
            .lines()
            .map(|line| {
                let columns: Vec<_> = line.split('\t').collect();
                (columns[2], columns[3], columns[4])
            })
            .collect();
        assert_eq!(
            readings,
            [
                ("steady-state", "50.000000", "flint"),
                ("first-use-product-only", "0.000001", "flint"),
                ("first-use-from-csr", "0.000010", "ntl"),
            ]
        );
    }
}

#[test]
fn forward_sparse_checks_the_first_product_before_sampling() {
    let mut h = Harness::new(Operation::SparseMatmat);
    let gf2 = h.stub("gf2", "forward", &[20]);
    let reference = h.stub("reference", "forward-corrupt", &[10]);
    let unit = h.measure(vec![gf2, reference]);
    assert!(matches!(unit.checks[1].outcome, Check::Mismatch { .. }));
    assert!(unit.samples.is_empty());
}

#[test]
fn forward_sparse_legacy_gf2_keeps_steady_state_and_has_no_mixed_first_use_ratio() {
    let mut h = Harness::new(Operation::SparseMatmat);
    let variants = vec![
        h.stub("gf2", "forward-legacy", &[20, 60]),
        h.stub("reference", "forward", &[10, 50]),
    ];
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Window,
        deadline: ChildDeadline::FromStub,
        minimum_ms: 100,
    }
    .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
    .unwrap();
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.ratio, Some(1.2));
    let first = unit.first_use.as_ref().unwrap();
    assert_eq!(first.ratio, None);
    assert_eq!(first.denominator_arm, Some(ArmName("reference".into())));
    assert_eq!(first.medians_ns[&ArmName("gf2".into())], 20.);
    assert_eq!(
        unit.first_use_kind(&ArmName("gf2".into())),
        Some(TimingKind::SparseProductOnly)
    );
    assert_eq!(
        unit.first_use_kind(&ArmName("reference".into())),
        Some(TimingKind::SparseFromCsr)
    );
}

#[test]
fn pair_filter_checks_selected_cells_and_skips_other_pairs() {
    let mut gemm = Harness::new(Operation::Gemm);
    let gf2 = gemm.stub("gf2", "good", &[1]);
    let selected = gemm.stub("selected", "good", &[1]);
    let variants = gemm.configured_variants(gf2, selected, Some(vec!["gemm/7^2".into()]));
    let unit = gemm.measure(variants);
    assert!(matches!(unit.checks[1].outcome, Check::Eligible));

    let mut charpoly = Harness::new(Operation::Charpoly);
    let gf2 = charpoly.stub("gf2", "good", &[1]);
    let excluded = charpoly.stub("excluded", "fail", &[1]);
    let variants = charpoly.configured_variants(gf2, excluded, Some(vec!["gemm/7^2".into()]));
    let count = PathBuf::from(format!("{}.count", variants[1].command[0]));
    let unit = charpoly.measure(variants);
    assert!(matches!(
        &unit.checks[1].outcome,
        Check::Ineligible { reason, .. } if reason == "not-selected"
    ));
    assert_eq!(
        serde_json::to_string(&unit.checks[1]).unwrap(),
        r#"{"arm":"excluded/workers-1/variant-0","outcome":{"status":"ineligible","reason":"not-selected"}}"#
    );
    assert!(!count.exists(), "unselected arm command was executed");
}

#[test]
fn forward_sparse_does_not_inherit_the_frozen_pair_ranking() {
    let cell = Harness::new(Operation::SparseMatmat).cell;
    let mut arm = ArmConfig {
        name: ArmName("reference".into()),
        command: vec!["true".into()],
        denominator: DenominatorKind::Native,
        pairs: Some(vec![]),
        budgets: None,
        rules: vec![ArmRule::Operations {
            allowed: vec![Operation::SparseMatmat],
        }],
    };
    assert!(arm.applies(cell, Budget::OneCore));
    arm.rules = vec![ArmRule::Operations {
        allowed: vec![Operation::Gemm],
    }];
    assert!(!arm.selects(cell, Budget::OneCore));
}

#[test]
fn arm_without_pairs_remains_eligible() {
    let mut h = Harness::new(Operation::Gemm);
    let reference = h.stub("reference", "good", &[1]);
    let count = PathBuf::from(format!("{}.count", reference.command[0]));
    let gf2 = h.stub("gf2", "good", &[1]);
    let variants = h.configured_variants(gf2, reference, None);
    let unit = h.measure(variants);
    assert!(matches!(unit.checks[1].outcome, Check::Eligible));
    assert!(count.exists());
}

#[test]
fn arm_budgets_limit_an_arm_to_the_listed_budgets_on_both_grids() {
    let config = |budgets: &str| {
        let text = format!(
            r#"[{{"name":"reference","command":["true"],"denominator":"native"{budgets}}}]"#
        );
        arm_configs(text.as_bytes())
    };
    let core_set = config(r#","budgets":["core-set"]"#).unwrap();
    let every = config("").unwrap();
    for field in [Field::F7D2, tower_field()] {
        let mut h = Harness::for_field(Operation::Gemm, field);
        h.identity.references.insert(
            every[0].name.clone(),
            ReferenceIdentity {
                executable: BinaryIdentity {
                    sha256: Some(Sha256Digest::of(b"present")),
                },
                libraries: vec![],
            },
        );
        for (arms, budget, expected) in [
            (&core_set, Budget::OneCore, Some("not-selected")),
            (&core_set, Budget::CoreSet, None),
            (&every, Budget::OneCore, None),
            (&every, Budget::CoreSet, None),
        ] {
            let variants = variants(
                Path::new("gf2"),
                arms,
                &h.identity,
                budget,
                &h.cpus,
                h.cell,
                Carrier::for_cell(h.cell),
            );
            let mut references = variants.iter().filter(|v| v.reference.is_some()).peekable();
            assert!(references.peek().is_some());
            assert!(references.all(|v| v.unavailable.as_deref() == expected));
        }
    }
    assert!(config(r#","budgets":[]"#).is_err());
    assert!(config(r#","budgets":["two-cores"]"#).is_err());
}

#[test]
fn missing_arms_are_those_a_selected_unit_needs() {
    let arms = arm_configs(
        br#"[
            {"name":"present","command":["true"],"denominator":"native"},
            {"name":"no-client","command":["true"],"denominator":"native"},
            {"name":"no-library","command":["true"],"denominator":"native"},
            {"name":"other-pair","command":["true"],"denominator":"native","pairs":["ple/7^2"]},
            {"name":"other-budget","command":["true"],"denominator":"native","budgets":["core-set"]},
            {"name":"other-operation","command":["true"],"denominator":"native",
             "rules":[{"rule":"operations","allowed":["rref"]}]}
        ]"#,
    )
    .unwrap();
    let found = BinaryIdentity {
        sha256: Some(Sha256Digest::of(b"present")),
    };
    let lost = BinaryIdentity { sha256: None };
    let references = arms
        .iter()
        .map(|arm| {
            let (executable, libraries) = match arm.name.0.as_str() {
                "present" => (found.clone(), vec![found.clone()]),
                "no-library" => (found.clone(), vec![found.clone(), lost.clone()]),
                _ => (lost.clone(), vec![]),
            };
            (
                arm.name.clone(),
                ReferenceIdentity {
                    executable,
                    libraries,
                },
            )
        })
        .collect();
    let missing = |field: Field, budget| {
        let cell = Harness::for_field(Operation::Gemm, field).cell;
        missing_arms(&arms, &references, &[(cell, budget)])
    };
    assert_eq!(
        missing(Field::F7D2, Budget::OneCore),
        ["no-client", "no-library"]
    );
    assert_eq!(
        missing(Field::F7D2, Budget::CoreSet),
        ["no-client", "no-library", "other-budget"]
    );
    // `pairs` does not apply off-grid.
    assert_eq!(
        missing(tower_field(), Budget::OneCore),
        ["no-client", "no-library", "other-pair"]
    );
}

#[test]
fn a_client_that_exits_with_an_error_fails_a_window_and_is_named_in_an_indication() {
    for field in [Field::F7D2, tower_field()] {
        let mut h = Harness::for_field(Operation::Gemm, field);
        let mut excluded = h.stub("excluded", "fail", &[1]);
        excluded.needed = false;
        let arms = vec![
            h.stub("gf2", "good", &[2]),
            h.stub("good", "good", &[1]),
            h.stub("old-client", "fail", &[1]),
            excluded,
        ];
        let unit = h.measure(arms.clone());
        assert_eq!(
            unit.failure.as_deref(),
            Some("reference arms failed their check: old-client")
        );
        assert_eq!(unit.ratio, None);
        // A later window measures the unit again.
        assert!(!unit.complete);

        h.mode = Mode::Indication;
        let unit = h.measure(arms.clone());
        assert_eq!(unit.failure, None);
        assert_eq!(unit.ratio, Some(2.));
        assert_eq!(failed_arms(&arms, &unit), ["old-client"]);
    }
}

#[test]
fn a_mismatching_arm_fails_a_window_and_is_named_in_an_indication() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "good", &[2]),
        h.stub("good", "good", &[1]),
        h.stub("wrong", "corrupt", &[1]),
    ];
    let unit = h.measure(arms.clone());
    assert_eq!(
        unit.failure.as_deref(),
        Some("reference arms mismatch gf2: wrong")
    );
    assert!(unit.samples.is_empty());
    assert!(!unit.complete);

    h.mode = Mode::Indication;
    let unit = h.measure(arms.clone());
    assert_eq!(unit.failure, None);
    assert_eq!(unit.ratio, Some(2.));
    assert_eq!(mismatching_arms(&arms, &unit), ["wrong"]);
    assert!(failed_arms(&arms, &unit).is_empty());
}

#[test]
fn agreed_toom_cook_arms_need_a_modulus_without_a_subleading_coefficient() {
    let arms_file = include_str!("../../arms.json").replace("${GF2_EXT_ROOT}", "./fixed-root");
    let arms = arm_configs(arms_file.as_bytes()).unwrap();
    let presentation = |name| -> Vec<_> {
        arms.iter()
            .filter(|arm| arm.command.windows(2).any(|args| args == ["--repr", name]))
            .collect()
    };
    let (agreed, binomial) = (presentation("agreed"), presentation("binomial"));
    assert_eq!((agreed.len(), binomial.len()), (16, 16));
    let field = |name: &str| {
        Field::ALL
            .iter()
            .chain(Field::OFF_GRID)
            .map(|field| field.spec())
            .find(|spec| spec.name == name)
            .unwrap()
    };
    // (field, terms of the modulus, whether its coefficient of degree d-1 is zero)
    for (name, terms, kept) in [
        ("7^2", 3, false),
        ("7^3", 3, false),
        ("31^2", 3, false),
        ("p62^2", 3, false),
        ("(2^31-1)^2", 2, true),
        ("65521^2", 2, true),
        ("251^3", 3, true),
        ("p62^4", 3, true),
    ] {
        let spec = field(name);
        assert_eq!(spec.modulus.iter().filter(|&&c| c != 0).count(), terms);
        let exclusion =
            |arm: &ArmConfig| arm.exclusion(spec.p, &spec.modulus, Some(Operation::Gemm));
        for arm in &agreed {
            if kept {
                assert_eq!(arm.defect(&spec.modulus), None, "{} on {name}", arm.name.0);
            } else {
                let reason = exclusion(arm).unwrap();
                assert!(reason.contains("modulus has a nonzero coefficient of degree d-1"));
            }
        }
        // The arbitrary-precision base has no characteristic bound.
        assert_eq!(
            agreed.iter().any(|arm| exclusion(arm).is_none()),
            kept,
            "{name}"
        );
        assert!(binomial
            .iter()
            .all(|arm| arm.defect(&spec.modulus).is_none()));
        if !kept {
            assert!(
                binomial.iter().any(|arm| exclusion(arm).is_none()),
                "{name}"
            );
        }
    }
}

#[test]
fn an_off_grid_window_skips_an_arm_with_a_known_defect_and_fails_on_any_other_wrong_arm() {
    let mut h = Harness::for_field(Operation::Gemm, Field::SUBLEADING);
    assert_eq!(h.cell.field.spec().modulus, [1, 1, 1]);
    let gf2 = h.stub("gf2", "good", &[4]);
    let slow = h.stub("slow", "good", &[2]);
    let fast = h.stub("fast", "good", &[1]);
    let wrong = h.stub("wrong", "corrupt", &[1]);
    let launched = PathBuf::from(format!("{}.count", wrong.command[0]));
    let mut run = |rules: Vec<ArmRule>| {
        let configs: Vec<_> = [(&slow, vec![]), (&fast, vec![]), (&wrong, rules)]
            .into_iter()
            .map(|(stub, rules)| ArmConfig {
                name: stub.name.clone(),
                command: stub.command.clone(),
                denominator: stub.denominator,
                // The frozen grid alone reads the pairs.
                pairs: Some(vec![]),
                budgets: None,
                rules,
            })
            .collect();
        h.identity.references = configs
            .iter()
            .map(|arm| (arm.name.clone(), reference_identity(b"present")))
            .collect();
        let mut arms = variants(
            Path::new("gf2"),
            &configs,
            &h.identity,
            Budget::OneCore,
            &h.cpus,
            h.cell,
            &[Carrier::Quotient],
        );
        arms[0] = gf2.clone();
        off_grid_unit_with_checks(&mut h, arms, |_, _| 10_000)
    };

    let unit = run(vec![ArmRule::ZeroSubleadingCoefficient {}]);
    assert!(matches!(
        &unit.checks[3].outcome,
        Check::Ineligible { reason, .. } if reason.contains("coefficient of degree d-1")
    ));
    assert!(
        !launched.exists(),
        "an arm with a known defect was executed"
    );
    assert_eq!(unit.failure, None);
    assert!(unit.complete);
    assert_eq!(unit.ratio, Some(4.));
    assert!(unit.denominator_arm.unwrap().0.starts_with("fast/"));

    let unit = run(vec![]);
    assert_eq!(
        unit.failure.as_deref(),
        Some("reference arms mismatch gf2: wrong")
    );
    assert!(unit.samples.is_empty());
    assert!(!unit.complete);
}

#[test]
fn a_window_unit_without_an_eligible_reference_is_timed_and_says_so() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("unsupported", "ineligible", &[1]),
    ];
    let unit = h.measure(arms.clone());
    assert_eq!(unit.failure, None);
    assert_eq!(unit.ratio, None);
    assert!(unit.complete);
    assert_eq!(eligibility_note(&arms, &unit), " eligible-references=none");

    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("ref", "good", &[1])];
    let unit = h.measure(arms.clone());
    assert_eq!(eligibility_note(&arms, &unit), "");
}

#[test]
fn an_arm_interrupted_by_the_deadline_is_checked_again_and_not_named_as_failed() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("good", "good", &[1]),
        h.stub("old-client", "fail", &[1]),
        h.stub("interrupted", "good", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms.clone(), Duration::from_secs(1), |arm, _| {
        if arm == "interrupted" {
            0
        } else {
            10_000
        }
    });
    assert!(
        matches!(&unit.checks[3].outcome, Check::Failed { reason } if reason == DEADLINE_EXCEEDED)
    );
    assert_eq!(unit.failure.as_deref(), Some(DEADLINE_EXCEEDED));
    assert_eq!(failed_arms(&arms, &unit), ["old-client"]);
    assert!(reusable(&h.events(), h.cell, Budget::OneCore, &h.identity).is_none());

    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(15), |_, _| 10_000);
    assert_eq!(unit.checks[3].outcome, Check::Eligible);
    assert_eq!(
        unit.failure.as_deref(),
        Some("reference arms failed their check: old-client")
    );
}

#[test]
fn a_failed_gf2_check_does_not_name_its_references_as_failed() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "fail", &[1]),
        h.stub("reference", "good", &[1]),
    ];
    let unit = h.measure(arms.clone());
    assert_eq!(unit.failure.as_deref(), Some("gf2 failed its check"));
    assert!(failed_arms(&arms, &unit).is_empty());
}

#[test]
fn a_library_the_loader_does_not_find_is_missing() {
    let listing = "\tlinux-vdso.so.1 (0x00007ffd)\n\
                   \tlibntl.so.44 => not found\n\
                   \tlibc.so.6 => /usr/lib/libc.so.6 (0x00007f00)\n\
                   \t/lib64/ld-linux-x86-64.so.2 => /usr/lib64/ld-linux-x86-64.so.2 (0x00007f01)\n";
    assert_eq!(
        library_paths(listing),
        [
            None,
            Some(PathBuf::from("/usr/lib/libc.so.6")),
            Some(PathBuf::from("/usr/lib64/ld-linux-x86-64.so.2")),
        ]
    );
}

#[test]
fn arm_configs_reject_unknown_pairs_by_name() {
    let error = arm_configs(
        br#"[{"name":"reference","command":["true"],"denominator":"native","pairs":["gemm/not-a-field"]}]"#,
    )
    .unwrap_err();
    assert!(error.to_string().contains("gemm/not-a-field"));
    assert!(arm_configs(
        br#"[{"name":"reference","command":["true"],"denominator":"native","pairs":[]}]"#,
    )
    .is_ok());
}

#[test]
fn arm_configs_reject_unknown_rules_and_keys() {
    let config = |rule: serde_json::Value| {
        serde_json::to_vec(&serde_json::json!([{
            "name": "reference", "command": ["true"], "denominator": "native", "rules": [rule],
        }]))
        .unwrap()
    };
    assert!(arm_configs(&config(serde_json::json!({
        "rule": "max-characteristic", "max": 7,
    })))
    .is_ok());
    for (rule, error) in [
        (
            serde_json::json!({ "rule": "min-characteristic", "min": 7 }),
            "unknown variant",
        ),
        (
            serde_json::json!({ "rule": "max-characteristic", "max": 7, "minimum": 2 }),
            "unknown field",
        ),
        (
            serde_json::json!({ "rule": "evaluation-points", "minimum": 2 }),
            "unknown field",
        ),
    ] {
        assert!(arm_configs(&config(rule))
            .unwrap_err()
            .to_string()
            .contains(error));
    }
}

#[test]
fn window_configuration_encoding_is_pinned() {
    let arms_file = include_str!("../../arms.json").replace("${GF2_EXT_ROOT}", "./fixed-root");
    let arms = arm_configs(arms_file.as_bytes()).unwrap();
    let cpus = CpuSet::parse("2,4-5").unwrap();
    let encoding = serde_json::to_vec(&configuration(&arms, &cpus, Grid::Frozen, None)).unwrap();
    let digest = serde_json::to_string(&Sha256Digest::of(&encoding)).unwrap();
    assert_eq!(
        digest,
        "\"89f7b6a6f16c7b36d86c9aa0ab7d88c47d00efad17059b97690d5d42ed4c078b\""
    );
}

#[test]
fn transform_arm_is_informative_on_frozen_rref_cells() {
    let harness = Harness::new(Operation::Gemm);
    for cell in cells().into_iter().chain(crate::grid::off_grid_cells()) {
        for &budget in Budget::ALL {
            let arms = variants(
                Path::new("gfpn-gf2-arm"),
                &[],
                &harness.identity,
                budget,
                &harness.cpus,
                cell,
                Carrier::for_cell(cell),
            );
            let transform = arms
                .iter()
                .find(|arm| arm.name.0 == RrefMode::TRANSFORM_ARM);
            if Grid::for_field(cell.field) == Grid::Frozen && cell.operation == Operation::Rref {
                let transform = transform.unwrap();
                assert_eq!(
                    transform.command,
                    ["gfpn-gf2-arm", RrefMode::TRANSFORM_FLAG]
                );
                assert_eq!(transform.workers, arms[0].workers);
                assert_eq!(transform.denominator, DenominatorKind::None);
                assert!(transform.reference.is_none());
            } else {
                assert!(transform.is_none());
            }
        }
    }
}

#[test]
fn off_grid_covers_frozen_workloads_and_square_full_rank_rrefs_in_both_budgets() {
    let request =
        Request::parse(&["window", "baseline", "--grid", "offgrid"].map(String::from)).unwrap();
    let frozen = cells();
    let expected: Vec<_> = Field::OFF_GRID
        .iter()
        .flat_map(|&field| {
            frozen
                .iter()
                .filter(move |cell| cell.field == Field::ALL[0])
                .map(move |cell| Cell { field, ..*cell })
                .chain([64, 256, 1024].map(|order| Cell {
                    field,
                    operation: Operation::Rref,
                    rows: order,
                    cols: order,
                    regime: Regime::FullRank,
                }))
        })
        .collect();
    let pairs = |cells: &[Cell], budgets: &[Budget]| {
        let mut pairs: Vec<_> = cells
            .iter()
            .flat_map(|cell| budgets.iter().map(move |budget| (cell.id(), *budget)))
            .collect();
        pairs.sort_by_key(|(id, budget)| (id.clone(), *budget == Budget::CoreSet));
        pairs
    };
    let actual = pairs(&request.selected, &request.budgets);
    let expected = pairs(&expected, Budget::ALL);
    assert_eq!(actual.len(), expected.len());
    assert_eq!(actual, expected);
}

#[test]
fn off_grid_selection_has_its_own_snapshot_and_configuration() {
    let parse = |args: &[&str]| {
        Request::parse(&args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>()).unwrap()
    };
    let frozen = parse(&["window", "baseline"]);
    let off_grid = parse(&["window", "baseline", "--grid", "offgrid"]);
    assert_eq!(frozen.selected, cells());
    assert_eq!(off_grid.selected, crate::grid::off_grid_cells());
    let root = Path::new("evidence");
    assert_eq!(
        frozen.snapshot.directory(root, frozen.grid),
        root.join("baseline")
    );
    assert_eq!(
        off_grid.snapshot.directory(root, off_grid.grid),
        root.join("offgrid/snapshots/baseline")
    );
    let id = format!("{}/gemm/n64", Field::OFF_GRID[0].spec().name);
    let indication = parse(&["indicate", &id, "--budget", "core-set"]);
    assert_eq!(indication.grid, Grid::OffGrid);
    assert_eq!(indication.selected, [find_cell(&id).unwrap()]);
    assert_eq!(indication.budgets, [Budget::CoreSet]);

    let cpus = CpuSet::parse("2,4-5").unwrap();
    let frozen_config = configuration(&[], &cpus, frozen.grid, frozen.held_out_tower);
    let off_grid_config = configuration(&[], &cpus, off_grid.grid, off_grid.held_out_tower);
    assert!(off_grid_config.get("held_out_tower").is_none());
    assert_eq!(
        frozen_config["grid"],
        serde_json::to_value(frozen.selected).unwrap()
    );
    assert_eq!(
        off_grid_config["grid"],
        serde_json::to_value(off_grid.selected).unwrap()
    );
    assert!(frozen_config.get("offgrid_sha256").is_none());
    assert_eq!(
        Sha256Digest::of(&serde_json::to_vec(&frozen_config).unwrap()).to_string(),
        "13e5c066f0ff24602f0e19e00cc51866d74dc709530aea942ab03649f54c83fe"
    );
    assert_eq!(
        off_grid_config["offgrid_sha256"],
        serde_json::json!(Sha256Digest::of(crate::grid::OFF_GRID_BYTES))
    );
}

fn tower_field() -> Field {
    Field::OFF_GRID
        .iter()
        .copied()
        .find(|field| field.has_tower())
        .expect("tower fixtures require an off-grid tower")
}

#[test]
fn held_out_window_covers_every_off_grid_cell_only_on_one_core() {
    let tower = tower_field().spec().name;
    let request = Request::parse(
        &[
            "window",
            "closure",
            "--held-out",
            &tower,
            "--deadline-s",
            "42",
        ]
        .map(String::from),
    )
    .unwrap();
    assert_eq!(request.grid, Grid::OffGrid);
    assert_eq!(request.held_out_tower, Some(tower_field()));
    assert_eq!(request.selected, Grid::OffGrid.cells());
    assert_eq!(request.budgets, [Budget::OneCore]);
    assert_eq!(request.deadline_s, 42);
    for grid in ["frozen", "offgrid"] {
        let ordinary =
            Request::parse(&["window", "closure", "--grid", grid].map(String::from)).unwrap();
        assert_eq!(ordinary.budgets, Budget::ALL);
        assert!(Request::parse(
            &["window", "closure", "--grid", grid, "--held-out", &tower].map(String::from)
        )
        .is_err());
    }
    let flat = Field::OFF_GRID.iter().find(|f| !f.has_tower()).unwrap();
    // Simulate a different designation even with only one tower fixture.
    let tower_cell = request
        .selected
        .iter()
        .find(|c| c.field == tower_field())
        .unwrap();
    assert!(matches!(
        selected_carriers(*tower_cell, Some(*flat)),
        [Carrier::Quotient]
    ));
    for invalid in ["unknown", &flat.spec().name] {
        assert!(
            Request::parse(&["window", "closure", "--held-out", invalid].map(String::from))
                .is_err()
        );
    }
}

fn held_out_trial(h: &mut Harness, gf2: &str, reference: &str) -> Unit {
    let arm = h.stub("gf2", gf2, &[1, 5]);
    let mut arms = variants(
        Path::new(&arm.command[0]),
        &[],
        &h.identity,
        Budget::OneCore,
        &h.cpus,
        h.cell,
        selected_carriers(h.cell, Some(tower_field())),
    );
    arms.push(h.stub("reference", reference, &[1, 20]));
    h.measure(arms)
}

#[test]
fn held_out_tower_rounds_and_reuse_are_specific_to_the_selection() {
    let tower = tower_field();
    let mut h = Harness::for_field(Operation::Gemm, tower);
    let digest = |selection| {
        let config = configuration(&[], &h.cpus, Grid::OffGrid, selection);
        assert_eq!(config["held_out_tower"], serde_json::json!(selection));
        Sha256Digest::of(&serde_json::to_vec(&config).unwrap())
    };
    let ordinary = digest(None);
    h.identity.configuration_sha256 = digest(Some(tower));
    let unit = held_out_trial(&mut h, "good", "good");
    assert_eq!(completed_rounds(&unit), 5);
    assert_eq!(unit.ratio, Some(0.25));
    let events = h.events();
    let resumed = reusable(&events, h.cell, Budget::OneCore, &h.identity).unwrap();
    assert_eq!(resumed.medians_ns[&ArmName("gf2-tower".into())], 5.);
    h.identity.configuration_sha256 = ordinary;
    assert!(reusable(&events, h.cell, Budget::OneCore, &h.identity).is_none());
}

#[test]
fn held_out_logs_an_unavailable_reference_and_a_failed_tower() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    held_out_trial(&mut h, "good", "ineligible");
    held_out_trial(&mut h, "ineligible", "good");
    let units: Vec<_> = h
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Unit { unit } => Some(unit),
            _ => None,
        })
        .collect();
    let [missing, failed] = units.as_slice() else {
        panic!("missing held-out unit")
    };
    assert_eq!(missing.ratio, None);
    assert!(matches!(
        missing.checks[1].outcome,
        Check::Ineligible { .. }
    ));
    assert_eq!(completed_rounds(missing), 5);
    assert_eq!(failed.checks[0].arm.0, "gf2-tower");
    assert!(failed.failure.is_some());
    assert!(!failed.complete);
}

#[test]
fn off_grid_variants_offer_each_cell_to_all_configurations_in_both_budgets() {
    let arms_file = include_str!("../../arms.json").replace("${GF2_EXT_ROOT}", "./fixed-root");
    let arms = arm_configs(arms_file.as_bytes()).unwrap();
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    h.identity.references.extend(arms.iter().map(|arm| {
        (
            arm.name.clone(),
            ReferenceIdentity {
                executable: BinaryIdentity {
                    sha256: Some(Sha256Digest::of(b"present")),
                },
                libraries: vec![],
            },
        )
    }));
    let cpus = CpuSet::parse("2-5").unwrap();
    let outside = |arm: &ArmConfig, budget| {
        let listed = arm.budgets.as_ref().is_none_or(|b| b.contains(&budget));
        (!listed).then_some("not-selected")
    };
    for cell in Grid::OffGrid.cells() {
        let held = variants(
            Path::new("gf2"),
            &arms,
            &h.identity,
            Budget::OneCore,
            &cpus,
            cell,
            selected_carriers(cell, Some(h.cell.field)),
        );
        assert_eq!(held.len(), 1 + arms.len());
        assert!(held.iter().all(|v| v.workers == Some(1)));
        assert_eq!(held[0].unavailable, None);
        assert!(held[0].reference.is_none());
        if cell.field == h.cell.field {
            assert_eq!(held[0].command, ["gf2", "--carrier", "tower"]);
        } else {
            assert_eq!(held[0].command, ["gf2"]);
        }
        assert!(held[1..]
            .iter()
            .zip(&arms)
            .all(|(v, a)| v.reference.as_ref() == Some(&a.name)
                && v.unavailable.as_deref() == outside(a, Budget::OneCore)));
        for &budget in Budget::ALL {
            let variants = variants(
                Path::new("gf2"),
                &arms,
                &h.identity,
                budget,
                &cpus,
                cell,
                selected_carriers(cell, None),
            );
            let (second, variants): (Vec<_>, Vec<_>) = variants
                .into_iter()
                .partition(|variant| variant.name.0.ends_with("-pool-worker"));
            assert_eq!(!second.is_empty(), in_both_threads(cell, budget));
            let (gf2, references) = variants.split_at(if cell.field.has_tower() { 3 } else { 2 });
            assert_eq!(gf2[0].name.0, "gf2");
            if cell.field.has_tower() {
                assert_eq!(gf2[1].name.0, "gf2-tower");
                assert_eq!(gf2[1].command[1..], ["--carrier", "tower"]);
            }
            let runtime = gf2.last().unwrap();
            assert_eq!(runtime.name.0, "gf2-runtime");
            assert_eq!(runtime.command[1..], ["--carrier", "runtime"]);
            let spec = cell.field.spec();
            assert_eq!(
                runtime.unavailable.is_some(),
                spec.p == 2 && spec.degree > 128
            );
            assert!(gf2.iter().all(|variant| variant.reference.is_none()
                && variant.workers == (budget == Budget::OneCore).then_some(1)));

            let workers: &[_] = match budget {
                Budget::OneCore => &[1],
                Budget::CoreSet => &[1, 4],
            };
            assert_eq!(references.len(), arms.len() * workers.len());
            for (arm, variants) in arms.iter().zip(references.chunks_exact(workers.len())) {
                for (variant, &workers) in variants.iter().zip(workers) {
                    assert_eq!(variant.reference.as_ref(), Some(&arm.name));
                    assert_eq!(variant.workers, Some(workers));
                    assert_eq!(
                        variant.unavailable.as_deref(),
                        outside(arm, budget),
                        "{} on {}",
                        arm.name.0,
                        cell.id()
                    );
                }
            }
        }
    }
}

#[test]
fn off_grid_carriers_share_reference_selection_and_denominator() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let quotient = h.stub("gf2", "good", &[1, 10]);
    let mut tower = h.stub("gf2-tower", "good", &[1, 5]);
    tower.reference = None;
    let mut runtime = h.stub("gf2-runtime", "good", &[1, 40]);
    runtime.reference = None;
    let reference = h.stub("reference", "good", &[11_000_000_000, 20]);
    let mut variants = h.configured_variants(quotient, reference, Some(vec![]));
    assert_eq!(variants[1].command[1..], ["--carrier", "tower"]);
    assert_eq!(variants[2].command[1..], ["--carrier", "runtime"]);
    assert_eq!(variants[2].unavailable, None);
    variants[1] = tower;
    variants[2] = runtime;
    let unit = h.measure(variants);
    assert!(unit.complete, "{unit:?}");
    assert_eq!(completed_rounds(&unit), 5);
    assert_eq!(
        unit.denominator_arm,
        Some(ArmName("reference/workers-1/variant-0".into()))
    );
    assert_eq!(unit.ratio, Some(0.5));
    assert_eq!(unit.ratio_for(&ArmName("gf2-tower".into())), Some(0.25));
    assert_eq!(
        unit.ratio_between(&ArmName("gf2-runtime".into()), &ArmName("gf2".into())),
        Some(4.)
    );
}

fn check_elapsed(record: &serde_json::Value) -> Duration {
    serde_json::from_value(record["check_elapsed"].clone()).unwrap()
}

#[test]
fn off_grid_defers_slow_first_reference_then_rechecks_it_under_d12() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let mut tower = h.stub("gf2-tower", "good", &[1]);
    tower.reference = None;
    let variants = vec![
        h.stub("gf2", "good", &[1]),
        tower,
        h.stub("slow-first", "good", &[1]),
        h.stub("fast", "good", &[2]),
    ];
    let clock = std::cell::Cell::new(Instant::now());
    let mut check_order = Vec::new();
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Window,
        deadline: ChildDeadline::Wall(clock.get() + Duration::from_secs(12)),
        minimum_ms: 0,
    }
    .measure_with(
        h.cell,
        Budget::OneCore,
        &h.fixture,
        h.root.path(),
        || clock.get(),
        |variant, cell, fixture, out, minimum, cpus, deadline| {
            let start = clock.get();
            let (end, elapsed) = match deadline {
                ChildDeadline::OffGridCheck(end) => {
                    check_order.push(variant.name.0.clone());
                    let millis = match variant.name.0.as_str() {
                        "gf2" => 1600,
                        "gf2-tower" => 750,
                        "slow-first" => 30_000,
                        "fast" => 100,
                        _ => unreachable!(),
                    };
                    (end, Duration::from_millis(millis))
                }
                ChildDeadline::Wall(end) => (end, Duration::from_millis(1)),
                ChildDeadline::FromStub | ChildDeadline::OffGridFromStub => unreachable!(),
            };
            if start + elapsed >= end {
                clock.set(end);
                return Err(CheckTimeout::Running.into());
            }
            clock.set(start + elapsed);
            invoke(
                variant,
                cell,
                fixture,
                out,
                minimum,
                cpus,
                ChildDeadline::FromStub,
            )
        },
    )
    .unwrap();
    assert_eq!(
        check_order,
        ["gf2", "gf2-tower", "slow-first", "fast", "slow-first"]
    );
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.denominator_arm, Some(ArmName("fast".into())));
    assert_eq!(unit.ratio, Some(0.5));
    assert_eq!(completed_rounds(&unit), 5);
    assert!(unit
        .samples
        .iter()
        .all(|sample| sample.arm.0 != "slow-first"));
    let slow_checks: Vec<_> = h
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Check { check, .. } if check.arm.0 == "slow-first" => Some(check),
            _ => None,
        })
        .collect();
    assert_eq!(slow_checks.len(), 2);
    assert_eq!(slow_checks[0].outcome, Check::Deferred { pass_count: 1 });
    assert_eq!(
        slow_checks[0].check_elapsed,
        Some(Duration::from_millis(3750))
    );
    assert_eq!(slow_checks[1].check_elapsed, Some(Duration::from_secs(3)));
    assert_eq!(
        slow_checks[1].outcome,
        Check::Ineligible {
            reason: "dominated".into(),
            dominance: Some(Dominance {
                fastest_check: Duration::from_millis(100),
                bound: Duration::from_secs(3),
                output_verified: false,
            }),
        }
    );
}

#[test]
fn off_grid_only_deferred_reference_finishes_on_first_retry() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("slow", "good", &[2]),
        h.stub("unsupported", "ineligible", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(20), |arm, _| {
        if arm == "slow" {
            14_000_000
        } else {
            10_000
        }
    });
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.ratio, Some(0.5));
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| matches!(
                e,
                Event::Check {
                    check: CheckedArm {
                        outcome: Check::Deferred { .. },
                        ..
                    },
                    ..
                }
            ))
            .count(),
        1
    );
}

#[test]
fn off_grid_previous_budget_guides_check_without_reusing_its_result() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("slow", "good", &[2])];
    let times = |arm: &str, _: usize| if arm == "slow" { 14_000_000 } else { 10_000 };
    let first = off_grid_unit_with_checks(&mut h, arms.clone(), times);
    let next = off_grid_with_prior(&mut h, arms, Duration::from_secs(16), &first.checks, times);
    assert!(next.complete);
    assert_eq!(next.checks[1].outcome, Check::Eligible);
    assert_eq!(next.checks[1].check_elapsed, Some(Duration::from_secs(14)));
    assert_eq!(completed_rounds(&next), 5);
}

#[test]
fn off_grid_doubles_the_provisional_bound_until_a_reference_passes() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("slow", "good", &[2]),
        h.stub("faster-on-retry", "good", &[4]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(20), |arm, call| {
        match (arm, call) {
            ("slow", _) | ("faster-on-retry", 0) => 3_300_000,
            ("faster-on-retry", _) => 1_100_000,
            _ => 10_000,
        }
    });
    assert!(unit.complete, "{unit:?}");
    assert_eq!(
        unit.denominator_arm,
        Some(ArmName("faster-on-retry".into()))
    );
    assert_eq!(unit.ratio, Some(0.25));
    assert_eq!(
        unit.checks[1].check_elapsed,
        Some(Duration::from_millis(3300))
    );
    let deferred: Vec<_> = h
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Check { check, .. } if matches!(check.outcome, Check::Deferred { .. }) => {
                assert_eq!(check.check_elapsed, Some(Duration::from_secs(3)));
                assert_eq!(check.outcome, Check::Deferred { pass_count: 1 });
                Some(check.arm.0)
            }
            _ => None,
        })
        .collect();
    assert_eq!(deferred, ["slow", "faster-on-retry"]);
    assert_eq!(unit.checks[1].outcome, Check::ineligible("pruned"));
    assert_eq!(unit.checks[2].outcome, Check::Eligible);
}

#[test]
fn off_grid_deadline_preserves_deferral_without_a_completed_reference() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("deferred", "good", &[1]),
        h.stub("interrupted", "good", &[1]),
        h.stub("unstarted", "fail", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(4), |arm, _| match arm {
        "deferred" | "interrupted" => 0,
        _ => 10_000,
    });
    assert!(!unit.complete);
    assert_eq!(unit.denominator_arm, None);
    assert_eq!(unit.ratio, None);
    assert!(unit
        .failure
        .as_deref()
        .is_some_and(|reason| reason.contains("before any reference check completed")));
    let checks = serde_json::to_value(&unit.checks).unwrap();
    assert_eq!(checks[1]["outcome"]["status"], "deferred");
    assert_eq!(checks[1]["outcome"]["pass_count"], 1);
    assert_eq!(check_elapsed(&checks[1]), Duration::from_secs(3));
    assert_eq!(checks[2]["outcome"]["status"], "failed");
    assert_eq!(checks[2]["outcome"]["reason"], "deadline exceeded");
    assert_eq!(checks[3]["outcome"]["status"], "not-reached");
    assert!(checks[3].get("check_elapsed").is_none());
    assert!(!h.root.path().join("deferred.py.count").exists());
    assert!(!h.root.path().join("unstarted.py.count").exists());
}

#[test]
fn off_grid_stops_dominated_checks_and_preserves_failures() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    h.mode = Mode::Indication;
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("first-failure", "fail", &[1]),
        h.stub("fast", "good", &[1]),
        h.stub("exit-124", "deadline", &[1]),
        h.stub("exit-137", "exit-137", &[1]),
        h.stub("signaled", "signal-kill", &[1]),
        h.stub("slow", "good", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(15), |arm, _| match arm {
        "slow" => 0,
        "fast" => 20_000,
        _ => 10_000,
    });
    assert!(unit.complete, "{unit:?}");
    let checks = serde_json::to_value(&unit.checks).unwrap();
    assert!(checks[0].get("check_elapsed").is_none());
    for index in [1, 3, 4, 5] {
        assert_eq!(checks[index]["outcome"]["status"], "failed");
        assert_ne!(checks[index]["outcome"]["reason"], "deadline exceeded");
        assert_eq!(check_elapsed(&checks[index]), Duration::from_millis(10));
    }
    let dominated = &checks[6];
    let outcome = &dominated["outcome"];
    assert_eq!(outcome["status"], "ineligible");
    assert_eq!(outcome["reason"], "dominated");
    assert_eq!(outcome["dominance"]["output_verified"], false);
    let fastest = Duration::from_millis(20);
    let bound = Duration::from_secs(3);
    assert_eq!(check_elapsed(&checks[2]), fastest);
    assert_eq!(
        outcome["dominance"]["fastest_check"],
        serde_json::json!(fastest)
    );
    assert_eq!(outcome["dominance"]["bound"], serde_json::json!(bound));
    assert_eq!(check_elapsed(dominated), bound);
    assert!(!h.root.path().join("slow.py.count").exists());
    assert!(unit.samples.iter().all(|sample| sample.arm.0 != "slow"));
}

#[test]
fn off_grid_unit_deadline_distinguishes_interrupted_and_unstarted_checks() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("fast", "good", &[1]),
        h.stub("interrupted", "good", &[1]),
        h.stub("unstarted", "fail", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(1), |arm, _| match arm {
        "interrupted" => 0,
        _ => 10_000,
    });
    assert!(!unit.complete);
    let checks = serde_json::to_value(&unit.checks).unwrap();
    assert_eq!(checks[2]["outcome"]["status"], "failed");
    assert_eq!(checks[2]["outcome"]["reason"], "deadline exceeded");
    assert_eq!(check_elapsed(&checks[2]), Duration::from_millis(980));
    assert_eq!(checks[3]["outcome"]["status"], "not-reached");
    assert!(checks[3].get("check_elapsed").is_none());
    assert!(!h.root.path().join("unstarted.py.count").exists());
}

#[test]
fn bounded_stops_a_check_at_its_deadline() {
    let h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let cpus = h.cpus.affinity(Budget::OneCore);
    let started = h.root.path().join("started");
    let command = [
        "sh".to_owned(),
        "-c".to_owned(),
        "touch \"$1\"; exec sleep 1000".to_owned(),
        "check".to_owned(),
        started.to_string_lossy().into_owned(),
    ];
    let past = Instant::now() - Duration::from_secs(1);
    let error = bounded(&command, &cpus, ChildDeadline::OffGridCheck(past)).unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&CheckTimeout::BeforeLaunch));
    let error = bounded(&command, &cpus, ChildDeadline::Wall(past)).unwrap_err();
    assert_eq!(error.to_string(), "deadline exceeded");
    assert!(!started.exists());

    // The child never exits by itself, so only the deadline returns the call.
    let end = Instant::now() + Duration::from_millis(50);
    let error = bounded(&command, &cpus, ChildDeadline::OffGridCheck(end)).unwrap_err();
    let timeout = error.downcast_ref::<CheckTimeout>();
    assert!(
        timeout == Some(&CheckTimeout::Running)
            || (timeout == Some(&CheckTimeout::BeforeLaunch) && !started.exists()),
        "{error}"
    );
    let end = Instant::now() + Duration::from_millis(50);
    let error = bounded(&command, &cpus, ChildDeadline::Wall(end)).unwrap_err();
    assert_eq!(error.to_string(), "deadline exceeded");
}

#[test]
fn bounded_kills_a_descendant_that_outlives_its_parent() {
    let h = Harness::for_field(Operation::Gemm, Field::F7D2);
    let cpus = h.cpus.affinity(Budget::OneCore);
    let pid_file = h.root.path().join("descendant");
    // The background sleep inherits stdout and survives the death of its parent.
    let command = [
        "sh".to_owned(),
        "-c".to_owned(),
        "sleep 1000 & echo $! > \"$1\"; exec sleep 1000".to_owned(),
        "check".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    ];
    for off_grid in [false, true] {
        let _ = fs::remove_file(&pid_file);
        let end = Instant::now() + Duration::from_millis(200);
        let deadline = if off_grid {
            ChildDeadline::OffGridCheck(end)
        } else {
            ChildDeadline::Wall(end)
        };
        // The call returns only once no process holds the output pipes.
        let error = bounded(&command, &cpus, deadline).unwrap_err();
        if off_grid {
            let timeout = error.downcast_ref::<CheckTimeout>();
            assert!(
                timeout == Some(&CheckTimeout::Running)
                    || (timeout == Some(&CheckTimeout::BeforeLaunch) && !pid_file.exists()),
                "{error}"
            );
        } else {
            assert_eq!(error.to_string(), "deadline exceeded");
        }
        if let Ok(pid) = fs::read_to_string(&pid_file) {
            let stat = fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
            // A killed descendant is gone, a zombie, or still exiting
            // (`PF_EXITING`, bit 0x4 of the stat flags field).
            let alive = stat.as_deref().is_ok_and(|stat| {
                let Some((_, rest)) = stat.rsplit_once(") ") else {
                    return true;
                };
                let fields: Vec<&str> = rest.split_whitespace().collect();
                let exiting = fields
                    .get(6)
                    .and_then(|flags| flags.parse::<u64>().ok())
                    .is_some_and(|flags| flags & 0x4 != 0);
                !(rest.starts_with('Z') || rest.starts_with('X') || exiting)
            });
            assert!(!alive, "descendant {} survives: {stat:?}", pid.trim());
        }
    }
}

#[test]
fn bounded_stops_a_command_that_closes_its_output_early() {
    let h = Harness::for_field(Operation::Gemm, Field::F7D2);
    let cpus = h.cpus.affinity(Budget::OneCore);
    let command = [
        "sh".to_owned(),
        "-c".to_owned(),
        "exec >&- 2>&-; exec sleep 1000".to_owned(),
    ];
    for off_grid in [false, true] {
        let end = Instant::now() + Duration::from_millis(200);
        let deadline = if off_grid {
            ChildDeadline::OffGridCheck(end)
        } else {
            ChildDeadline::Wall(end)
        };
        let error = bounded(&command, &cpus, deadline).unwrap_err();
        if off_grid {
            assert!(
                matches!(
                    error.downcast_ref::<CheckTimeout>(),
                    Some(CheckTimeout::Running | CheckTimeout::BeforeLaunch)
                ),
                "{error}"
            );
        } else {
            assert_eq!(error.to_string(), "deadline exceeded");
        }
    }
}

#[test]
fn off_grid_timing_prunes_checks_beyond_twice_the_fastest() {
    let mut h = Harness::for_field(Operation::Gemm, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("too-far", "good", &[1]),
        h.stub("best", "good", &[1]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(15), |arm, _| match arm {
        "too-far" => 2_000_000,
        _ => 10_000,
    });
    let checks = serde_json::to_value(&unit.checks).unwrap();
    assert_eq!(check_elapsed(&checks[1]), Duration::from_secs(2));
    assert_eq!(check_elapsed(&checks[2]), Duration::from_millis(10));
    assert_eq!(checks[1]["outcome"]["status"], "ineligible");
    assert_eq!(checks[1]["outcome"]["reason"], "pruned");
    assert_eq!(completed_rounds(&unit), 5);
    assert_eq!(unit.samples.len(), 10);
    assert!(unit.samples.iter().all(|sample| sample.arm.0 != "too-far"));
}

#[test]
fn off_grid_forward_sparse_times_a_fast_product_even_if_its_check_is_slow() {
    let mut h = Harness::for_field(Operation::SparseMatvec, Field::OFF_GRID[0]);
    let arms = vec![
        h.stub("gf2", "forward", &[20]),
        h.stub("fast-check", "forward", &[30]),
        h.stub("fast-product", "forward", &[10]),
    ];
    let unit = off_grid_unit_within(&mut h, arms, Duration::from_secs(15), |arm, _| {
        if arm == "fast-product" {
            2_000_000
        } else {
            10_000
        }
    });
    assert!(unit.complete, "{unit:?}");
    assert!(unit.pruning.is_none());
    assert_eq!(
        unit.first_use.unwrap().denominator_arm,
        Some(ArmName("fast-product".into()))
    );
}

/// Runs one off-grid unit whose check calls take the scripted durations; the
/// k-th check call of an arm takes `script(arm, k)` microseconds; 0 is a check timeout.
fn off_grid_unit_with_checks(
    h: &mut Harness,
    variants: Vec<Variant>,
    script: impl Fn(&str, usize) -> u64,
) -> Unit {
    off_grid_unit_within(h, variants, Duration::from_secs(600), script)
}

/// Runs one off-grid unit with a `unit` deadline on an injected clock. The k-th
/// check call of an arm takes `script(arm, k)` microseconds and every other call
/// one millisecond; a call reaching its deadline, or scripted 0, runs until that
/// deadline and is stopped there. A call that completes runs the stub with its
/// exit status preserved, as a timed check runs its arm.
fn off_grid_unit_within(
    h: &mut Harness,
    variants: Vec<Variant>,
    unit: Duration,
    script: impl Fn(&str, usize) -> u64,
) -> Unit {
    off_grid_with_prior(h, variants, unit, &[], script)
}

fn off_grid_with_prior(
    h: &mut Harness,
    variants: Vec<Variant>,
    unit: Duration,
    previous_checks: &[CheckedArm],
    script: impl Fn(&str, usize) -> u64,
) -> Unit {
    let clock = std::cell::Cell::new(Instant::now());
    let mut calls: BTreeMap<String, usize> = BTreeMap::new();
    Engine {
        previous_checks,
        log: &mut h.log,
        identity: &h.identity,
        variants,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: h.mode,
        deadline: ChildDeadline::Wall(clock.get() + unit),
        minimum_ms: 0,
    }
    .measure_with(
        h.cell,
        Budget::OneCore,
        &h.fixture,
        h.root.path(),
        || clock.get(),
        |variant, cell, fixture, out, minimum, cpus, deadline| {
            let start = clock.get();
            let (end, elapsed, stub) = match deadline {
                ChildDeadline::OffGridCheck(end) => {
                    let call = calls.entry(variant.name.0.clone()).or_default();
                    *call += 1;
                    let micros = script(&variant.name.0, *call - 1);
                    let elapsed = (micros > 0).then(|| Duration::from_micros(micros));
                    (end, elapsed, ChildDeadline::OffGridFromStub)
                }
                ChildDeadline::Wall(end) => {
                    (end, Some(Duration::from_millis(1)), ChildDeadline::FromStub)
                }
                ChildDeadline::FromStub | ChildDeadline::OffGridFromStub => unreachable!(),
            };
            if start > end {
                return Err(CheckTimeout::BeforeLaunch.into());
            }
            match elapsed {
                Some(elapsed) if start + elapsed < end => clock.set(start + elapsed),
                _ => {
                    clock.set(end);
                    return Err(if matches!(stub, ChildDeadline::OffGridFromStub) {
                        CheckTimeout::Running.into()
                    } else {
                        "deadline exceeded".into()
                    });
                }
            }
            invoke(variant, cell, fixture, out, minimum, cpus, stub)
        },
    )
    .unwrap()
}

fn tie_arms(h: &Harness, names: &[&str]) -> Vec<Variant> {
    std::iter::once("gf2")
        .chain(names.iter().copied())
        .map(|name| h.stub(name, "good", &[1]))
        .collect()
}

#[test]
fn off_grid_times_every_reference_tied_with_the_fastest_check() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b", "c", "d"]);
    // Four checks within the 1 % floor of 100 ms; the rank cap alone kept three.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, _| match arm {
        "a" => 100_000,
        "b" => 100_500,
        "c" => 100_900,
        "d" => 100_200,
        _ => 1_000,
    });
    let timed: BTreeSet<_> = unit.medians_ns.keys().map(|arm| arm.0.as_str()).collect();
    assert_eq!(timed, BTreeSet::from(["gf2", "a", "b", "c", "d"]));
    let pruning = unit.pruning.as_ref().unwrap();
    assert!(pruning.pruned.is_empty());
    assert_eq!(pruning.margin_source, MarginSource::Floor);
    assert_eq!(pruning.tie_limit, Duration::from_millis(101));
}

#[test]
fn off_grid_margin_follows_the_spread_of_repeated_checks() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b", "c", "d", "e"]);
    // The fastest arm's repeated checks span 10 %, so 108 ms ties and 120 ms does not.
    // Every reference within twice the fastest check is repeated.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, call| match (arm, call) {
        ("a", 1) => 110_000,
        ("a", _) => 100_000,
        ("b" | "c" | "d", _) => 108_000,
        ("e", _) => 120_000,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert!((pruning.tie_margin - 0.10).abs() < 1e-9, "{pruning:?}");
    assert_eq!(pruning.margin_source, MarginSource::Spread);
    let a = pruning.repeated.iter().find(|r| r.arm.0 == "a").unwrap();
    assert_eq!(a.checks, [100, 110, 100].map(Duration::from_millis));
    assert_eq!(pruning.repeated.len(), 5);
    assert_eq!(pruning.tie_limit, Duration::from_millis(110));
    assert!(unit.medians_ns.contains_key(&ArmName("d".into())));
    assert!(!unit.medians_ns.contains_key(&ArmName("e".into())));
}

#[test]
fn off_grid_times_the_faster_configuration_whose_first_check_was_slower() {
    // Replays 31^6/gemm/64x64 core-set of generality-3: equal true check times,
    // the faster configuration's single first check 4.5 % above the fastest and
    // repeated checks jittering by 4 %.
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["fq-auto", "fq-nmod-ks"]);
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, call| match (arm, call) {
        ("fq-auto", 0) => 100_000,
        ("fq-auto", 1) => 104_000,
        ("fq-auto", _) => 96_000,
        ("fq-nmod-ks", 0) => 104_500,
        ("fq-nmod-ks", 1) => 96_000,
        ("fq-nmod-ks", _) => 104_000,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Spread);
    assert!(pruning.pruned.is_empty(), "{pruning:?}");
    assert!(unit.medians_ns.contains_key(&ArmName("fq-nmod-ks".into())));
    assert!(unit.medians_ns.contains_key(&ArmName("fq-auto".into())));
}

#[test]
fn off_grid_measures_the_margin_for_a_singleton_window() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "far"]);
    // Only `a` lies within twice the fastest check; its own spread sets the margin.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, call| match (arm, call) {
        ("a", 1) => 105_000,
        ("a", _) => 100_000,
        ("far", _) => 250_000,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Spread);
    assert!((pruning.tie_margin - 0.05).abs() < 1e-9, "{pruning:?}");
    assert_eq!(pruning.repeated.len(), 1);
    assert_eq!(pruning.pruned.len(), 1);
    assert_eq!(pruning.pruned[0].arm.0, "far");
}

#[test]
fn off_grid_reference_failing_a_repeated_check_is_not_timed() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    h.mode = Mode::Indication;
    let mut arms = tie_arms(&h, &["next"]);
    arms.insert(1, h.stub("fast", "corrupt-second", &[1]));
    // `fast` has the fastest first check, then returns a wrong result.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, _| match arm {
        "fast" => 100_000,
        "next" => 101_000,
        _ => 1_000,
    });
    assert!(
        matches!(unit.checks[1].outcome, Check::Mismatch { .. }),
        "{:?}",
        unit.checks[1]
    );
    assert!(!unit.medians_ns.contains_key(&ArmName("fast".into())));
    assert_eq!(unit.denominator_arm, Some(ArmName("next".into())));
    let pruning = unit.pruning.as_ref().unwrap();
    let fast = pruning.repeated.iter().find(|r| r.arm.0 == "fast").unwrap();
    assert_eq!(fast.checks, [Duration::from_millis(100)]);
    assert!(h.events().iter().any(|event| matches!(event,
        Event::Check { check, .. } if check.arm.0 == "fast"
            && matches!(check.outcome, Check::Mismatch { .. })
    )));
}

#[test]
fn off_grid_without_a_measured_spread_times_the_whole_window() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b", "far"]);
    // Every repeat times out, so no reference holds two checks. The window ties
    // although `b` is 50 % above `a`; only `far` lies beyond twice the fastest.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, call| match (arm, call) {
        (_, 1..) => 0,
        ("a", _) => 100_000,
        ("b", _) => 150_000,
        ("far", _) => 250_000,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Unmeasured);
    assert!(unit.medians_ns.contains_key(&ArmName("a".into())));
    assert!(unit.medians_ns.contains_key(&ArmName("b".into())));
    assert!(!unit.medians_ns.contains_key(&ArmName("far".into())));
    assert_eq!(pruning.pruned.len(), 1);
}

#[test]
fn off_grid_one_measured_reference_sets_the_margin_for_cut_short_ones() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b", "c", "d"]);
    // `a` is repeated (6 % spread); `b`, `c` and `d` are cut short and keep one check.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, call| match (arm, call) {
        ("a", 1) => 106_000,
        ("a", _) => 100_000,
        ("b", 0) => 105_000,
        ("c", 0) => 106_000,
        ("d", 0) => 150_000,
        (_, 1..) => 0,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Spread);
    assert!((pruning.tie_margin - 0.06).abs() < 1e-9, "{pruning:?}");
    for timed in ["a", "b", "c"] {
        assert!(
            unit.medians_ns.contains_key(&ArmName(timed.into())),
            "{timed}"
        );
    }
    assert_eq!(pruning.pruned.len(), 1);
    assert_eq!(pruning.pruned[0].arm.0, "d");
}

#[test]
fn off_grid_identical_repeats_leave_the_floor_as_the_recorded_guard() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b"]);
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, _| match arm {
        "a" => 100_000,
        "b" => 100_500,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Floor);
    assert!(pruning.repeated.iter().all(|r| r.checks.len() == 3));
}

#[test]
fn off_grid_window_failing_its_repeats_times_the_survivors_unpruned() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    h.mode = Mode::Indication;
    let mut arms = tie_arms(&h, &["c", "d"]);
    arms.insert(1, h.stub("a", "corrupt-second", &[1]));
    arms.insert(2, h.stub("b", "corrupt-second", &[1]));
    // `a` and `b` fill the window and fail their repeats; `c` and `d` lie beyond
    // twice the fastest first check, so nothing measured them. Both are timed.
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, _| match arm {
        "a" => 100_000,
        "b" => 101_000,
        "c" => 250_000,
        "d" => 300_000,
        _ => 1_000,
    });
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.margin_source, MarginSource::Unmeasured);
    assert!(pruning.pruned.is_empty(), "{pruning:?}");
    assert!(unit.medians_ns.contains_key(&ArmName("c".into())));
    assert!(unit.medians_ns.contains_key(&ArmName("d".into())));
    assert!(!unit.medians_ns.contains_key(&ArmName("a".into())));
}

#[test]
fn off_grid_records_each_pruned_reference_outside_the_margin() {
    let mut h = Harness::for_field(Operation::Gemm, tower_field());
    let arms = tie_arms(&h, &["a", "b", "far"]);
    let unit = off_grid_unit_with_checks(&mut h, arms, |arm, _| match arm {
        "a" => 100_000,
        "b" => 100_500,
        "far" => 250_000,
        _ => 1_000,
    });
    assert!(unit.medians_ns.contains_key(&ArmName("b".into())));
    assert!(!unit.medians_ns.contains_key(&ArmName("far".into())));
    let pruning = unit.pruning.as_ref().unwrap();
    assert_eq!(pruning.tie_margin, D12.tie_floor);
    assert_eq!(pruning.margin_source, MarginSource::Floor);
    assert_eq!(pruning.fastest_check, Duration::from_millis(100));
    assert_eq!(pruning.tie_limit, Duration::from_millis(101));
    // Outside twice the fastest check, so never repeated.
    assert_eq!(pruning.repeated.len(), 2);
    assert_eq!(pruning.pruned.len(), 1);
    assert_eq!(pruning.pruned[0].arm.0, "far");
    assert_eq!(pruning.pruned[0].check_elapsed, Duration::from_millis(250));
    let record = serde_json::to_value(&unit).unwrap();
    assert_eq!(record["pruning"]["pruned"][0]["arm"], "far");
    assert_eq!(
        unit.checks[3].outcome,
        Check::ineligible("pruned"),
        "the check record keeps the pruned outcome"
    );
}

fn reference_identity(tag: &[u8]) -> ReferenceIdentity {
    ReferenceIdentity {
        executable: BinaryIdentity {
            sha256: Some(Sha256Digest::of(tag)),
        },
        libraries: vec![],
    }
}

/// Writes a log with one run record and one complete unit per median list.
fn write_minimum_log(
    h: &Harness,
    name: &str,
    build: &[u8],
    units: &[(Budget, &[(&str, f64)])],
) -> PathBuf {
    let path = h.root.path().join(name);
    let mut identity = h.identity.clone();
    identity.references = ["flint", "ntl"]
        .map(|arm| (ArmName(arm.into()), reference_identity(build)))
        .into();
    let mut log = ExecutionLog::open(&path).unwrap();
    log.append(&Event::Run {
        snapshot: Snapshot::parse(name.replace('.', "-")).unwrap(),
        mode: Mode::Window,
        budgets: Budget::ALL.to_vec(),
        deadline_s: 1,
        run: Box::new(
            RunRecord::observe(
                &RepositoryRoot::containing(Path::new(".")).unwrap(),
                Sha256Digest::of(b"config"),
                1,
                RngIdentity {
                    algorithm: RngAlgorithm::SplitMix64,
                    version: "test".into(),
                },
            )
            .unwrap(),
        ),
        identity: identity.clone(),
        configuration: serde_json::Value::Null,
        units_sha256: None,
        gf2_core_features: None,
    })
    .unwrap();
    for &(budget, medians) in units {
        log.append(&Event::Unit {
            unit: Box::new(Unit {
                cell: h.cell,
                budget,
                identity: identity.clone(),
                checks: vec![],
                samples: vec![],
                medians_ns: medians
                    .iter()
                    .map(|&(arm, ns)| (ArmName(arm.into()), ns))
                    .collect(),
                denominator_arm: None,
                denominator_kind: DenominatorKind::Native,
                ratio: None,
                first_use: None,
                failure: None,
                complete: true,
                pruning: None,
            }),
        })
        .unwrap();
    }
    path
}

#[test]
fn minimum_reading_reports_the_smallest_reference_median_with_its_source() {
    let h = Harness::new(Operation::Gemm);
    let first = write_minimum_log(
        &h,
        "first.jsonl",
        b"build",
        &[
            (
                Budget::CoreSet,
                &[
                    ("gf2", 10.),
                    ("flint/workers-1/variant-0", 30.),
                    ("ntl/workers-1/variant-1", 25.),
                ],
            ),
            (
                Budget::OneCore,
                &[("gf2", 1.), ("flint/workers-1/variant-0", 90.)],
            ),
        ],
    );
    let second = write_minimum_log(
        &h,
        "second.jsonl",
        b"build",
        &[(
            Budget::CoreSet,
            &[
                ("gf2", 2.),
                ("flint/workers-6/variant-1", 20.),
                ("ntl/workers-1/variant-1", 25.),
            ],
        )],
    );
    let minima = minimum::minima(&[first.clone(), second.clone()]).unwrap();
    let got: Vec<_> = minima
        .iter()
        .map(|m| (m.budget, m.median_ns, m.arm.0.as_str(), &m.log))
        .collect();
    assert!(minima
        .iter()
        .all(|m| m.timing_kind == TimingKind::IncludingFirstCall));
    assert_eq!(
        got,
        [
            (Budget::OneCore, 90., "flint/workers-1/variant-0", &first),
            (Budget::CoreSet, 20., "flint/workers-6/variant-1", &second),
        ]
    );
}

#[test]
fn minimum_reading_refuses_logs_with_different_reference_builds() {
    let h = Harness::new(Operation::Gemm);
    let units: &[(Budget, &[(&str, f64)])] =
        &[(Budget::CoreSet, &[("flint/workers-1/variant-0", 3.)])];
    let old = write_minimum_log(&h, "old.jsonl", b"build-1", units);
    let new = write_minimum_log(&h, "new.jsonl", b"build-2", units);
    let error = minimum::minima(&[old, new]).unwrap_err().to_string();
    assert!(error.contains("reference build identities"), "{error}");
}

#[test]
fn unit_records_without_pruning_parse_and_reuse_requires_equal_identity() {
    let h = Harness::new(Operation::Gemm);
    let path = write_minimum_log(
        &h,
        "old.jsonl",
        b"build",
        &[(Budget::CoreSet, &[("gf2", 1.)])],
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("pruning"),
        "absent pruning is not serialized"
    );
    let events: Vec<Event> = ExecutionLog::read(&path).unwrap();
    let mut other = h.identity.clone();
    assert!(reusable(&events, h.cell, Budget::CoreSet, &other).is_none());
    let Event::Unit { unit } = &events[1] else {
        panic!("unit record expected")
    };
    other = unit.identity.clone();
    assert!(reusable(&events, h.cell, Budget::CoreSet, &other).is_some());
    other.driver_sha256 = Sha256Digest::of(b"another driver");
    assert!(reusable(&events, h.cell, Budget::CoreSet, &other).is_none());
}

#[test]
fn stubs_exclude_bad_arms_and_select_fastest_median_in_rotating_rounds() {
    let mut h = Harness::new(Operation::Gemm);
    h.mode = Mode::Indication;
    let arms = vec![
        h.stub("gf2", "good", &[1, 18, 2, 8, 14, 6]),
        h.stub("slow", "good", &[1, 900, 10, 40, 70, 30]),
        h.stub("fast", "good", &[1, 90, 1, 4, 7, 3]),
        h.stub("wrong", "corrupt", &[1]),
        h.stub("unsupported", "ineligible", &[1]),
        h.stub("failure", "fail", &[1]),
        h.stub("unparsable", "garbage", &[1]),
    ];
    let unit = h.measure(arms);
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.denominator_kind, DenominatorKind::Native);
    assert_eq!(unit.denominator_arm, Some(ArmName("fast".into())));
    assert_eq!(unit.ratio, Some(2.));
    assert!(
        matches!(&unit.checks[3].outcome, Check::Mismatch {location} if location.contains("element 0, coefficient 0"))
    );
    assert!(
        matches!(&unit.checks[4].outcome, Check::Ineligible {reason, ..} if reason == "unsupported field")
    );
    assert!(matches!(unit.checks[5].outcome, Check::Failed { .. }));
    assert!(matches!(unit.checks[6].outcome, Check::Failed { .. }));
    for round in 0..5 {
        let names: Vec<_> = unit
            .samples
            .iter()
            .filter(|s| s.round == round)
            .map(|s| s.arm.0.as_str())
            .collect();
        let base = ["gf2", "slow", "fast"];
        assert_eq!(
            names,
            rotation(3, round)
                .iter()
                .map(|&i| base[i])
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| matches!(e, Event::Sample { .. }))
            .count(),
        15
    );
    assert_eq!(completed_rounds(&unit), 5);
}

#[test]
fn frozen_window_takes_five_rounds_after_a_long_check() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "good", &[1, 1, 2, 3, 4, 5]),
        h.stub("reference", "good", &[10_000_000_001, 10]),
    ];
    let unit = h.measure(arms);

    assert!(unit.complete, "{unit:?}");
    assert_eq!(completed_rounds(&unit), 5);
    assert_eq!(unit.ratio, Some(0.3));
}

#[test]
fn indication_deadline_keeps_one_complete_round() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "one-round", &[1]),
        h.stub("reference", "one-round", &[1]),
    ];
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants: arms,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Indication,
        deadline: ChildDeadline::FromStub,
        minimum_ms: 0,
    }
    .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
    .unwrap();

    assert_eq!(unit.ratio, Some(1.), "{unit:?}");
    assert_eq!(completed_rounds(&unit), 1);
    assert!(!unit.complete);
    assert!(unit.failure.is_none());
    assert_eq!(unit.samples.len(), 2);
    assert!(unit.samples.iter().all(|sample| sample.round == 0));
    assert!(h.events().iter().any(|event| matches!(event,
        Event::Unit { unit } if !unit.complete && unit.samples.len() == 2
    )));
}

#[test]
fn indication_deadline_before_first_round_has_no_ratio() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "no-round", &[1]),
        h.stub("reference", "no-round", &[1]),
    ];
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants: arms,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Indication,
        deadline: ChildDeadline::FromStub,
        minimum_ms: 0,
    }
    .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
    .unwrap();

    assert_eq!(unit.ratio, None);
    assert_eq!(completed_rounds(&unit), 0);
    assert!(!unit.complete);
    assert!(unit
        .failure
        .as_deref()
        .is_some_and(|failure| failure.contains("deadline exceeded")));
}

#[test]
fn window_deadline_after_one_round_remains_incomplete() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "one-round", &[1]),
        h.stub("reference", "one-round", &[1]),
    ];
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants: arms,
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Window,
        deadline: ChildDeadline::FromStub,
        minimum_ms: 0,
    }
    .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
    .unwrap();

    assert_eq!(unit.ratio, None);
    assert!(!unit.complete);
    assert!(unit
        .failure
        .as_deref()
        .is_some_and(|failure| failure.contains("deadline exceeded")));
}

#[test]
fn factor_checks_apply_to_gf2_and_all_references() {
    let mut h = Harness::new(Operation::Ple);
    h.mode = Mode::Indication;
    let behaviors = [
        "good",
        "broken-L",
        "broken-E",
        "bad-P",
        "shape",
        "reconstruct",
        "rank",
    ];
    let mut arms = vec![h.stub("gf2", "good", &[1])];
    arms.extend(
        behaviors
            .iter()
            .enumerate()
            .map(|(i, b)| h.stub(&format!("ref{i}"), b, &[1])),
    );
    let unit = h.measure(arms);
    assert!(unit.complete, "{unit:?}");
    assert!(matches!(unit.checks[1].outcome, Check::Eligible));
    for check in &unit.checks[2..] {
        assert!(matches!(check.outcome, Check::Failed { .. }), "{check:?}");
    }
    let arms = vec![h.stub("gf2", "broken-L", &[1])];
    let unit = h.measure(arms);
    assert!(!unit.complete);
    assert!(unit.failure.unwrap().contains("gf2"));
}

#[test]
fn consensus_failure_requires_distinct_references_and_no_matching_reference() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("ref1", "corrupt", &[1]),
        h.stub("ref2", "corrupt", &[1]),
    ];
    let unit = h.measure(arms);
    assert!(unit.failure.unwrap().contains("agreeing references"));
    assert!(unit.samples.is_empty());
    let mut arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("variant1", "corrupt", &[1]),
        h.stub("variant2", "corrupt", &[1]),
    ];
    arms[2].reference = arms[1].reference.clone();
    let unit = h.measure(arms.clone());
    assert_eq!(
        unit.failure.as_deref(),
        Some("reference arms mismatch gf2: variant1; no reference matches gf2")
    );
    h.mode = Mode::Indication;
    let unit = h.measure(arms);
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.denominator_kind, DenominatorKind::None);
    assert_eq!(unit.ratio, None);
}

#[test]
fn fallback_denominator_and_budget_variants() {
    let mut h = Harness::new(Operation::SparseRref);
    let gf2 = h.stub("gf2", "good", &[2]);
    let mut fallback = h.stub("fallback", "good", &[1]);
    fallback.denominator = DenominatorKind::Fallback;
    assert_eq!(
        h.measure(vec![gf2, fallback]).denominator_kind,
        DenominatorKind::Fallback
    );
    let config = ArmConfig {
        name: ArmName("reference".into()),
        command: vec!["absent".into()],
        denominator: DenominatorKind::Fallback,
        pairs: None,
        budgets: None,
        rules: Vec::new(),
    };
    h.identity.references.insert(
        config.name.clone(),
        ReferenceIdentity {
            executable: BinaryIdentity { sha256: None },
            libraries: vec![],
        },
    );
    let arms = variants(
        Path::new("gf2"),
        std::slice::from_ref(&config),
        &h.identity,
        Budget::CoreSet,
        &CpuSet::parse("2-5").unwrap(),
        h.cell,
        Carrier::for_cell(h.cell),
    );
    assert_eq!(
        arms.iter().map(|a| a.workers).collect::<Vec<_>>(),
        [None, Some(1), Some(4)]
    );
    assert_eq!(arms[1].unavailable.as_deref(), Some("absent"));
    h.identity
        .references
        .get_mut(&config.name)
        .unwrap()
        .executable
        .sha256 = Some(Sha256Digest::of(b"present"));
    let mut dense = h.cell;
    dense.operation = Operation::Gemm;
    let arms = variants(
        Path::new("gf2"),
        &[config],
        &h.identity,
        Budget::OneCore,
        &h.cpus,
        dense,
        Carrier::for_cell(dense),
    );
    assert!(arms[1]
        .unavailable
        .as_ref()
        .unwrap()
        .contains("only eligible"));
}

#[test]
fn timing_failure_is_not_complete() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "good", &[1]),
        h.stub("fail-later", "fail-timing", &[1]),
    ];
    let unit = h.measure(arms);
    assert!(!unit.complete);
    assert!(unit.failure.is_some());
}

#[test]
fn child_deadline_and_sample_floor_are_enforced() {
    let mut h = Harness::new(Operation::Gemm);
    let gf2 = h.stub("gf2", "deadline", &[1]);
    let unit = Engine {
        previous_checks: &[],
        log: &mut h.log,
        identity: &h.identity,
        variants: vec![gf2],
        affinity: h.cpus.affinity(Budget::OneCore),
        mode: Mode::Window,
        deadline: ChildDeadline::FromStub,
        minimum_ms: 0,
    }
    .measure(h.cell, Budget::OneCore, &h.fixture, h.root.path())
    .unwrap();
    assert!(!unit.complete);
    assert!(
        matches!(&unit.checks[0].outcome, Check::Failed {reason} if reason.contains("deadline exceeded"))
    );
    let gf2 = h.stub("gf2", "good", &[1]);
    let error = invoke(
        &gf2,
        h.cell,
        &h.fixture,
        &h.root.path().join("floor"),
        100,
        &h.cpus.affinity(Budget::OneCore),
        ChildDeadline::FromStub,
    )
    .err()
    .expect("a reply below the sample floor must fail");
    assert_eq!(error.to_string(), "invalid cell or timing in arm reply");
}

#[test]
fn each_pinned_identity_change_requires_new_measurement() {
    let mut h = Harness::new(Operation::Gemm);
    h.identity.references.insert(
        ArmName("ref".into()),
        ReferenceIdentity {
            executable: BinaryIdentity {
                sha256: Some(Sha256Digest::of(b"ref")),
            },
            libraries: vec![BinaryIdentity {
                sha256: Some(Sha256Digest::of(b"lib")),
            }],
        },
    );
    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("ref", "good", &[1])];
    let original = h.measure(arms.clone());
    let events = h.events();
    assert!(reusable(&events, h.cell, Budget::OneCore, &h.identity).is_some());
    let sample_count = events
        .iter()
        .filter(|e| matches!(e, Event::Sample { .. }))
        .count();
    assert!(
        reuse_unit(&mut h.log, &events, h.cell, Budget::OneCore, &h.identity)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| matches!(e, Event::Sample { .. }))
            .count(),
        sample_count
    );
    assert_eq!(
        fs::read_to_string(h.root.path().join("ref.py.count")).unwrap(),
        "6"
    );
    let base = h.identity.clone();
    for component in 0..8 {
        h.identity = base.clone();
        let changed = Sha256Digest::of(b"changed");
        match component {
            0 => h.identity.gf2_sha256 = changed,
            1 => {
                h.identity
                    .references
                    .get_mut(&ArmName("ref".into()))
                    .unwrap()
                    .executable
                    .sha256 = Some(changed)
            }
            2 => {
                h.identity
                    .references
                    .get_mut(&ArmName("ref".into()))
                    .unwrap()
                    .libraries[0]
                    .sha256 = Some(changed)
            }
            3 => h.identity.driver_sha256 = changed,
            4 => h.identity.configuration_sha256 = changed,
            5 => h.identity.master_seed += 1,
            6 => h.identity.host.cpu.model.push_str(" changed"),
            7 => h.identity.fixture_sha256 = changed,
            _ => unreachable!(),
        }
        assert!(
            reusable(&events, h.cell, Budget::OneCore, &h.identity).is_none(),
            "component {component}"
        );
        assert!(
            reuse_unit(&mut h.log, &events, h.cell, Budget::OneCore, &h.identity)
                .unwrap()
                .is_none()
        );
        let unit = h.measure(arms.clone());
        assert!(unit.complete, "{unit:?}");
        assert_eq!(unit.identity, h.identity);
        assert!(reusable(&h.events(), h.cell, Budget::OneCore, &h.identity).is_some());
    }
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| matches!(e, Event::Unit { .. }))
            .count(),
        9
    );
    assert_ne!(original.identity, h.identity);
    assert_eq!(
        fs::read_to_string(h.root.path().join("ref.py.count")).unwrap(),
        "54"
    );
}

#[test]
fn a_changed_rule_of_any_kind_requires_a_new_measurement() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("ref", "good", &[1])];
    let digest = |rules: serde_json::Value| {
        let config = serde_json::json!([{
            "name": "ref", "command": ["true"], "denominator": "native", "rules": rules,
        }]);
        let configs = arm_configs(&serde_json::to_vec(&config).unwrap()).unwrap();
        let cpus = CpuSet::parse("2,4-5").unwrap();
        let encoding = configuration(&configs, &cpus, Grid::Frozen, None);
        Sha256Digest::of(&serde_json::to_vec(&encoding).unwrap())
    };
    let bound = |max: u64| serde_json::json!({ "rule": "max-characteristic", "max": max });
    let defect = serde_json::json!({ "rule": "zero-subleading-coefficient" });

    h.identity.configuration_sha256 = digest(serde_json::json!([bound(7), defect]));
    assert!(h.measure(arms).complete);
    let events = h.events();
    for (rules, reused) in [
        (serde_json::json!([bound(7), defect]), true),
        (serde_json::json!([bound(7)]), false),
        (serde_json::json!([bound(31), defect]), false),
        (serde_json::json!([defect]), false),
        (serde_json::json!([]), false),
    ] {
        h.identity.configuration_sha256 = digest(rules.clone());
        let unit = reuse_unit(&mut h.log, &events, h.cell, Budget::OneCore, &h.identity).unwrap();
        assert_eq!(unit.is_some(), reused, "{rules}");
    }
}

#[test]
fn applied_workers_are_recorded_when_reported() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![h.stub("gf2", "workers", &[1]), h.stub("ref", "good", &[1])];
    let unit = h.measure(arms);
    assert!(unit.complete, "{unit:?}");
    let value = serde_json::to_value(&unit).unwrap();
    assert_eq!(value["checks"][0]["workers"], 3);
    assert!(value["checks"][1].get("workers").is_none());
    for sample in value["samples"].as_array().unwrap() {
        if sample["arm"] == "gf2" {
            assert_eq!(sample["workers"], 3);
        } else {
            assert!(sample.get("workers").is_none());
        }
    }
    for event in h.events() {
        match event {
            Event::Check { check, .. } if check.arm.0 == "gf2" => {
                assert_eq!(serde_json::to_value(check).unwrap()["workers"], 3);
            }
            Event::Sample { sample, .. } if sample.arm.0 == "gf2" => {
                assert_eq!(serde_json::to_value(sample).unwrap()["workers"], 3);
            }
            _ => {}
        }
    }
}

#[test]
fn affinity_uses_the_wrapper_applied_mask() {
    let status = "Name:\tgfpn-compare\nCpus_allowed_list:\t1,3-5,9\nMems_allowed_list:\t0\n";
    let cpus = CpuSet::from_status(status).unwrap();
    assert_eq!(cpus.affinity(Budget::CoreSet), "1,3,4,5,9");
    assert_eq!(cpus.affinity(Budget::OneCore), "1");
    assert_eq!(cpus.0.len(), 5);
    assert!(CpuSet::from_status("Name: gfpn-compare").is_err());
    assert!(CpuSet::from_status("Cpus_allowed_list: 5-3").is_err());
    let current = CpuSet::current().unwrap();
    let output = Command::new("taskset")
        .args([
            "-c",
            &current.affinity(Budget::OneCore),
            "cat",
            "/proc/self/status",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        CpuSet::from_status(std::str::from_utf8(&output.stdout).unwrap())
            .unwrap()
            .0,
        vec![current.0[0]]
    );
}

#[test]
fn payload_sizes_coordinates_and_csr_structure_are_checked() {
    for op in [
        Operation::Minpoly,
        Operation::SparseMatmul,
        Operation::SparseRref,
    ] {
        let mut h = Harness::new(Operation::SparseRref);
        h.cell.operation = op;
        if op == Operation::Minpoly {
            h.cell.regime = Regime::DenseRandom;
        }
        write_fixture(h.cell, &h.fixture).unwrap();
        run_cell(h.cell, &h.fixture, &h.template, Some(1), Duration::ZERO).unwrap();
        assert!(!h.template.join("output.json").exists());
        assert!(check::validate(h.cell, &h.fixture, &h.template, None).is_ok());
        if op == Operation::Minpoly {
            let path = h.template.join("coefficients.bin");
            let original = fs::read(&path).unwrap();
            for bytes in [vec![], vec![0; 15], vec![0; (h.cell.rows + 2) * 16]] {
                fs::write(&path, bytes).unwrap();
                assert!(check::validate(h.cell, &h.fixture, &h.template, None).is_err());
            }
            fs::write(&path, &original).unwrap();
            let mut bytes = original;
            bytes[..8].copy_from_slice(&7u64.to_le_bytes());
            fs::write(&path, bytes).unwrap();
            assert!(check::validate(h.cell, &h.fixture, &h.template, None).is_err());
        } else {
            let name = if op == Operation::SparseRref {
                "R"
            } else {
                "C"
            };
            let path = h.template.join(format!("{name}.offsets.bin"));
            let original = fs::read(&path).unwrap();
            let mut bytes = original.clone();
            bytes[..8].copy_from_slice(&1u64.to_le_bytes());
            fs::write(&path, bytes).unwrap();
            assert!(check::validate(h.cell, &h.fixture, &h.template, None).is_err());
            fs::write(&path, original).unwrap();
            let path = h.template.join(format!("{name}.vals.bin"));
            let mut bytes = fs::read(&path).unwrap();
            bytes.extend_from_slice(&[0; 16]);
            fs::write(&path, bytes).unwrap();
            assert!(check::validate(h.cell, &h.fixture, &h.template, None).is_err());
        }
    }
}

#[test]
fn indication_deadline_defaults_to_sixty_seconds_and_takes_a_flag() {
    let args = |tail: &[&str]| -> Vec<String> {
        ["indicate", "7^2/gemm/n64"]
            .iter()
            .chain(tail)
            .map(|s| s.to_string())
            .collect()
    };
    assert_eq!(Request::parse(&args(&[])).unwrap().deadline_s, 60);
    let explicit = Request::parse(&args(&["--deadline-s", "900", "--budget", "core-set"])).unwrap();
    assert_eq!(
        (explicit.deadline_s, explicit.budgets),
        (900, vec![Budget::CoreSet])
    );
    let reordered =
        Request::parse(&args(&["--budget", "one-core", "--deadline-s", "600"])).unwrap();
    assert_eq!(
        (reordered.deadline_s, reordered.budgets),
        (600, vec![Budget::OneCore])
    );
    assert!(Request::parse(&args(&["--deadline-s", "soon"])).is_err());
}

fn units_request(text: &str, extra: &[&str]) -> Result<Request> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("units");
    fs::write(&path, text).unwrap();
    let mut args: Vec<String> = ["window", "subset", "--grid", "offgrid", "--units"]
        .map(String::from)
        .into();
    args.push(path.to_string_lossy().into_owned());
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    Request::parse(&args)
}

#[test]
fn units_file_selects_its_units_in_file_order() {
    let cells = Grid::OffGrid.cells();
    let (last, first) = (cells[cells.len() - 1], cells[0]);
    let text = format!(
        "{} core-set\n{} one-core\n{} one-core\n",
        last.id(),
        first.id(),
        last.id()
    );
    let request = units_request(&text, &["--deadline-s", "7"]).unwrap();
    assert_eq!(
        request.units.unwrap(),
        [
            (last, Budget::CoreSet),
            (first, Budget::OneCore),
            (last, Budget::OneCore)
        ]
    );
    assert_eq!(
        request.units_sha256,
        Some(Sha256Digest::of(text.as_bytes()))
    );
    assert_eq!(request.deadline_s, 7);
}

#[test]
fn units_file_refuses_unknown_duplicate_empty_and_malformed_selections() {
    let off_grid = Grid::OffGrid.cells()[0].id();
    let frozen = cells()[0].id();
    for text in [
        String::new(),
        "\n".into(),
        "no-such/cell/n1 one-core\n".into(),
        format!("{frozen} one-core\n"),
        format!("{off_grid} all-cores\n"),
        format!("{off_grid}\n"),
        format!("{off_grid} one-core extra\n"),
        format!("{off_grid} one-core\n{off_grid} one-core\n"),
    ] {
        assert!(units_request(&text, &[]).is_err(), "accepted {text:?}");
    }
    let tower = tower_field().spec().name;
    assert!(units_request(&format!("{off_grid} one-core\n"), &["--held-out", &tower]).is_err());
}

#[test]
fn without_units_the_window_runs_every_cell_in_both_budgets_in_grid_order() {
    let request =
        Request::parse(&["window", "baseline", "--grid", "offgrid"].map(String::from)).unwrap();
    let expected: Vec<_> = Grid::OffGrid
        .cells()
        .into_iter()
        .flat_map(|cell| Budget::ALL.iter().map(move |&budget| (cell, budget)))
        .collect();
    assert_eq!(request.units, None);
    assert_eq!(request.units_sha256, None);
    assert_eq!(every_budget(&request.selected, &request.budgets), expected);
}

#[test]
fn a_snapshot_refuses_a_run_with_a_different_units_file() {
    let h = Harness::new(Operation::Gemm);
    let path = write_minimum_log(&h, "units.jsonl", b"build", &[]);
    let mut events: Vec<Event> = ExecutionLog::read(&path).unwrap();
    let first = Sha256Digest::of(b"first");
    assert!(check_units(&events, None).is_ok());
    assert!(check_units(&events, Some(&first)).is_err());
    let Event::Run { units_sha256, .. } = &mut events[0] else {
        panic!("run record expected")
    };
    *units_sha256 = Some(first.clone());
    assert!(check_units(&events, Some(&first)).is_ok());
    assert!(check_units(&events, Some(&Sha256Digest::of(b"second"))).is_err());
    assert!(check_units(&events, None).is_err());
}

#[test]
fn checks_and_samples_state_the_calling_thread() {
    use CallingThread::{Main, PoolWorker};
    for (workers, expected) in [(Some(1), PoolWorker), (None, Main)] {
        let mut h = Harness::new(Operation::Gemm);
        let mut gf2 = h.stub("gf2", "good", &[1]);
        gf2.workers = workers;
        let arms = vec![
            gf2,
            h.stub("reference", "main", &[1]),
            h.stub("unsupported", "ineligible", &[1]),
        ];
        let unit = h.measure(arms);
        assert!(unit.complete, "{unit:?}");
        let threads: Vec<_> = unit.checks.iter().map(|c| c.calling_thread).collect();
        assert_eq!(threads, [Some(expected), Some(Main), None]);
        for event in h.events() {
            if let Event::Sample { sample, .. } = event {
                let of_arm = if sample.arm.0 == "gf2" {
                    expected
                } else {
                    Main
                };
                assert_eq!(sample.calling_thread, Some(of_arm));
            }
        }
        let record = serde_json::to_value(&unit).unwrap();
        assert_eq!(record["samples"][1]["calling_thread"], "main");
    }
}

#[test]
fn a_reported_calling_thread_that_contradicts_the_invocation_is_refused() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![
        h.stub("gf2", "pool-worker", &[1]),
        h.stub("reference", "pool-worker", &[1]),
    ];
    let unit = h.measure(arms);
    assert_eq!(unit.checks[0].outcome, Check::Eligible);
    assert!(matches!(&unit.checks[1].outcome, Check::Failed { reason }
        if reason.contains("another thread than Main")));

    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![h.stub("gf2", "main", &[1])];
    assert!(h.measure(arms).failure.is_some());
}

#[test]
fn records_without_a_calling_thread_stay_readable() {
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("ref", "good", &[1])];
    let mut record = serde_json::to_value(h.measure(arms)).unwrap();
    for list in ["checks", "samples"] {
        for entry in record[list].as_array_mut().unwrap() {
            assert!(entry
                .as_object_mut()
                .unwrap()
                .remove("calling_thread")
                .is_some());
        }
    }
    let unit: Unit = serde_json::from_value(record.clone()).unwrap();
    assert!(unit.samples.iter().all(|s| s.calling_thread.is_none()));
    assert_eq!(serde_json::to_value(&unit).unwrap(), record);
    assert_eq!(
        recorded_thread(&unit, &ArmName("gf2".into())),
        " calling_thread=unrecorded"
    );
}

#[test]
fn listed_core_set_cells_are_timed_from_both_threads() {
    let h = Harness::new(Operation::Gemm);
    let cpus = CpuSet::parse("2-5").unwrap();
    let arms = |cell, budget| {
        variants(
            Path::new("gf2"),
            &[],
            &h.identity,
            budget,
            &cpus,
            cell,
            Carrier::for_cell(cell),
        )
    };
    let mut listed = Vec::new();
    for cell in cells().into_iter().chain(crate::grid::off_grid_cells()) {
        assert!(!in_both_threads(cell, Budget::OneCore));
        let one_core = arms(cell, Budget::OneCore);
        assert!(one_core
            .iter()
            .all(|arm| arm.calling_thread() == CallingThread::PoolWorker));
        let (second, first): (Vec<_>, Vec<_>) = arms(cell, Budget::CoreSet)
            .into_iter()
            .partition(|arm| arm.calling_thread() == CallingThread::PoolWorker);
        assert_eq!(first.len(), one_core.len());
        if in_both_threads(cell, Budget::CoreSet) {
            listed.push(cell.id());
            assert_eq!(second[0].name.0, "gf2-pool-worker");
            assert_eq!(second.len(), 1 + usize::from(cell.field.has_tower()));
            assert!(second.iter().all(|arm| arm.workers == Some(4)));
            assert_eq!(second[0].command, first[0].command);
        } else {
            assert!(second.is_empty());
        }
    }
    let file: serde_json::Value =
        serde_json::from_str(include_str!("../../both-threads.json")).unwrap();
    let mut expected: Vec<String> = serde_json::from_value(file["core-set"].clone()).unwrap();
    expected.sort();
    listed.sort();
    assert_eq!(
        listed, expected,
        "every listed identifier names one grid cell"
    );
}

#[test]
fn both_readings_of_a_listed_cell_are_recorded() {
    let mut h = Harness::new(Operation::Gemm);
    let mut main = h.stub("gf2", "main", &[1, 30]);
    main.workers = None;
    let mut pooled = h.stub("gf2-pool-worker", "pool-worker", &[1, 10]);
    pooled.reference = None;
    let arms = vec![main, pooled, h.stub("reference", "good", &[1, 20])];
    let unit = h.measure(arms);
    assert!(unit.complete, "{unit:?}");
    assert_eq!(unit.ratio, Some(1.5));
    let pooled = ArmName("gf2-pool-worker".into());
    assert_eq!(unit.ratio_for(&pooled), Some(0.5));
    assert_eq!(
        recorded_thread(&unit, &pooled),
        " calling_thread=pool-worker"
    );
}

#[test]
fn a_listed_cell_passes_only_with_both_readings() {
    let listed = cells()
        .into_iter()
        .find(|&cell| in_both_threads(cell, Budget::CoreSet))
        .unwrap();
    let mut h = Harness::new(Operation::Gemm);
    let arms = vec![h.stub("gf2", "good", &[1]), h.stub("ref", "good", &[1])];
    let mut unit = h.measure(arms);
    unit.denominator_arm = Some(ArmName("ref".into()));
    unit.cell = listed;
    unit.budget = Budget::CoreSet;
    for (main, pooled, expected) in [
        (95.0, Some(95.0), " both_readings=pass"),
        (95.0, Some(96.0), " both_readings=fail"),
        (96.0, Some(95.0), " both_readings=fail"),
        (50.0, None, " both_readings=missing"),
    ] {
        unit.medians_ns = [
            ("ref", Some(100.0)),
            ("gf2", Some(main)),
            ("gf2-pool-worker", pooled),
        ]
        .into_iter()
        .filter_map(|(arm, ns)| Some((ArmName(arm.into()), ns?)))
        .collect();
        assert_eq!(
            both_readings(&unit, Carrier::Quotient, |arm| unit.ratio_for(arm)),
            expected
        );
    }
    unit.budget = Budget::OneCore;
    assert_eq!(
        both_readings(&unit, Carrier::Quotient, |arm| unit.ratio_for(arm)),
        ""
    );
}

#[test]
fn the_configuration_names_the_cells_timed_from_both_threads() {
    let cpus = CpuSet::parse("2,4-5").unwrap();
    for grid in [Grid::Frozen, Grid::OffGrid] {
        let expected: Vec<_> = grid
            .cells()
            .into_iter()
            .filter(|&cell| in_both_threads(cell, Budget::CoreSet))
            .map(Cell::id)
            .collect();
        assert!(!expected.is_empty());
        let config = configuration(&[], &cpus, grid, None);
        assert_eq!(config["both_threads"], serde_json::json!(expected));
    }
    let held_out = configuration(&[], &cpus, Grid::OffGrid, Some(tower_field()));
    assert!(held_out.get("both_threads").is_none());
}

#[test]
fn a_reference_cannot_take_the_name_of_a_pool_worker_arm() {
    assert!(arm_configs(
        br#"[{"name":"gf2-pool-worker","command":["true"],"denominator":"native"}]"#,
    )
    .is_err());
}

use super::*;
use crate::runner::{run_cell_variant, RrefMode};
use crate::{write_fixture, Regime};

fn small_cells(order: usize, grid: Grid) -> Result<Vec<(Cell, Cell)>> {
    if order == 0 || !order.is_multiple_of(8) {
        return Err("verify order must be a positive multiple of 8 (degree-8 regime)".into());
    }
    grid.cells()
        .into_iter()
        .map(|source| {
            let mut cell = source;
            cell.rows = order;
            cell.cols = if source.cols > source.rows {
                order.checked_mul(2).ok_or("verify order overflow")?
            } else {
                order
            };
            if matches!(cell.regime, Regime::Rank(_)) {
                cell.regime = Regime::Rank(order / 2);
            }
            if let Regime::RowWeight(weight) = cell.regime {
                cell.regime = Regime::RowWeight(weight.min(cell.cols));
            }
            cell.validate()?;
            Ok((source, cell))
        })
        .collect()
}

// This input is a verification witness, never a grid workload or timing cell.
struct CancellationFixture<'a> {
    cell: Cell,
    dir: &'a Path,
}
impl crate::grid::FieldTask for CancellationFixture<'_> {
    type Output = ();
    fn run<F: gf2_core::field::ConstField + gf2_core::field::FieldIdentity>(self) -> Result<()> {
        use crate::protocol::{write_data, Data, Manifest};
        use gf2_core::field::sparse_matrix::SparseFieldMatrix;
        let n = self.cell.rows;
        let mut coordinates = vec![0; self.cell.field.spec().degree];
        coordinates[1] = 1;
        let alpha = F::zero().from_prime_coords(&coordinates)?;
        let a =
            SparseFieldMatrix::from_triplets(n, n, [(0, 0, alpha), (0, 3, -alpha), (3, 2, -alpha)]);
        let b = SparseFieldMatrix::from_triplets(
            n,
            n,
            [
                (0, 1, alpha),
                (3, 1, alpha),
                (2, 2, alpha),
                (2, 0, F::one()),
            ],
        );
        let mut manifest = Manifest::new(self.cell);
        for (i, (name, matrix)) in [("A", a), ("B", b)].into_iter().enumerate() {
            manifest.operands.push(write_data(
                self.dir,
                name,
                &Data::Sparse(matrix),
                Some(crate::fixture::operand_seed(self.cell, i)),
            )?);
        }
        manifest.write(&self.dir.join("fixture.json"))
    }
}

fn reference_check(
    arm: &ArmConfig,
    variant: &Variant,
    cell: Cell,
    fixture: &Path,
    out: &Path,
    expected: Option<&Path>,
    cpus: &str,
) -> CheckedArm {
    let mut workers = None;
    let mut calling_thread = None;
    let field = cell.field.spec();
    let outcome = if let Some(reason) = arm
        .exclusion(field.p, field.degree, Some(cell.operation))
        .or(variant.unavailable.as_deref())
    {
        Check::ineligible(reason)
    } else if let Some(expected) = expected {
        match invoke_reference(variant, &cell.id(), fixture, out, cpus) {
            Ok(Err(reason)) => Check::ineligible(reason),
            Err(error) => Check::Failed {
                reason: error.to_string(),
            },
            Ok(Ok(time)) => {
                workers = time.workers;
                calling_thread = Some(time.calling_thread);
                Check::from_validation(check::validate(cell, fixture, out, Some(expected)))
            }
        }
    } else {
        Check::Failed {
            reason: "gf2 failed its check; comparison unavailable".into(),
        }
    };
    CheckedArm {
        arm: variant.name.clone(),
        outcome,
        workers,
        routes: None,
        check_elapsed: None,
        calling_thread,
    }
}

pub(super) fn invoke_reference(
    variant: &Variant,
    cell: &str,
    fixture: &Path,
    out: &Path,
    cpus: &str,
) -> Result<std::result::Result<Measurement, String>> {
    invoke_by_id(
        variant,
        cell,
        fixture,
        out,
        0,
        cpus,
        ChildDeadline::Wall(Instant::now() + Duration::from_secs(60)),
    )
}

pub(super) fn reference_variant(arm: &ArmConfig) -> Variant {
    Variant {
        name: arm.name.clone(),
        reference: Some(arm.name.clone()),
        command: arm.command.clone(),
        workers: Some(1),
        denominator: arm.denominator,
        unavailable: (!Path::new(&arm.command[0]).is_file()).then(|| "absent".into()),
    }
}

fn check_gf2(
    carrier: Carrier,
    cell: Cell,
    fixture: &Path,
    out: &Path,
    expected: Option<&Path>,
) -> CheckedArm {
    let (outcome, workers, routes, calling_thread) = if let Some(reason) = carrier.gap(cell) {
        (Check::ineligible(reason), None, None, None)
    } else {
        match run_cell_variant(
            cell,
            fixture,
            out,
            Some(1),
            Duration::ZERO,
            carrier,
            RrefMode::Reduced,
        ) {
            Ok(time) => {
                let outcome = Check::from_validation(check::validate(cell, fixture, out, expected));
                (
                    outcome,
                    Some(time.workers),
                    time.routes,
                    Some(time.calling_thread),
                )
            }
            Err(error) => (
                Check::Failed {
                    reason: error.to_string(),
                },
                None,
                None,
                None,
            ),
        }
    };
    CheckedArm {
        arm: ArmName(carrier.arm_name().into()),
        outcome,
        workers,
        routes,
        check_elapsed: None,
        calling_thread,
    }
}

pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new(mode: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "gfpn-{mode}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn read_arms() -> Result<Vec<u8>> {
    let root = RepositoryRoot::containing(&std::env::current_dir()?)?;
    Ok(fs::read(
        root.resolve(&"experiments/gfpn-compare/arms.json".parse()?),
    )?)
}

pub(super) fn main(args: &[String], out: &mut dyn Write) -> Result<()> {
    let mut order = None;
    let mut selected = None;
    let mut grid = None;
    const USAGE: &str = "verify expects --order N [--arm NAME] [--grid frozen|offgrid]";
    for pair in args.chunks(2) {
        let [key, value] = pair else {
            return Err(USAGE.into());
        };
        match key.as_str() {
            "--order" if order.is_none() => order = Some(value.parse::<usize>()?),
            "--arm" if selected.is_none() => selected = Some(value),
            "--grid" if grid.is_none() => grid = Some(Grid::parse(value)?),
            _ => return Err(USAGE.into()),
        }
    }
    let grid = grid.unwrap_or_default();
    let cells = small_cells(order.ok_or("verify requires --order N")?, grid)?;
    let mut cases: Vec<_> = cells
        .into_iter()
        .map(|(source, cell)| (source.id(), cell, false))
        .collect();
    for &field in crate::Field::ALL.iter().filter(|_| grid == Grid::Frozen) {
        for operation in [Operation::SparseMatmul, Operation::SparseMatmat] {
            let cell = Cell {
                field,
                operation,
                rows: 8,
                cols: 8,
                regime: Regime::RowWeight(2),
            };
            let cancellation = operation == Operation::SparseMatmul;
            let label = if cancellation {
                "constructed-cancellation"
            } else {
                "rectangular-dense-block"
            };
            cases.push((format!("{}/{label}", field.spec().name), cell, cancellation));
        }
    }
    let mut arms = arm_configs(&read_arms()?)?;
    if let Some(name) = selected {
        arms.retain(|arm| &arm.name.0 == name);
        if arms.is_empty() {
            return Err(format!("unknown arm: {name}").into());
        }
    }
    let scratch = Scratch::new("verify")?;
    let affinity = CpuSet::current()?.affinity(Budget::OneCore);
    let mut failures = 0;
    let variants: Vec<_> = arms.iter().map(reference_variant).collect();
    for (source, cell, cancellation) in cases {
        let workspace = scratch.0.join("unit");
        if workspace.exists() {
            fs::remove_dir_all(&workspace)?;
        }
        fs::create_dir(&workspace)?;
        let fixture = workspace.join("fixture");
        let expected = workspace.join("gf2");
        write_fixture(cell, &fixture)?;
        if cancellation {
            crate::grid::dispatch(
                cell.field,
                CancellationFixture {
                    cell,
                    dir: &fixture,
                },
            )?;
        }
        let mut checks: Vec<_> = Carrier::for_cell(cell)
            .iter()
            .map(|&carrier| {
                let (out, compare) = match carrier {
                    Carrier::Quotient => (expected.clone(), None),
                    Carrier::Tower | Carrier::Runtime => {
                        (workspace.join(carrier.arm_name()), Some(expected.as_path()))
                    }
                };
                check_gf2(carrier, cell, &fixture, &out, compare)
            })
            .collect();
        let gf2_ok = matches!(checks[0].outcome, Check::Eligible);
        for (index, (arm, variant)) in arms.iter().zip(&variants).enumerate() {
            checks.push(reference_check(
                arm,
                variant,
                cell,
                &fixture,
                &workspace.join(format!("arm-{index}")),
                gf2_ok.then_some(expected.as_path()),
                &affinity,
            ));
        }
        for check in checks {
            if matches!(check.outcome, Check::Mismatch { .. } | Check::Failed { .. }) {
                failures += 1;
            }
            writeln!(
                out,
                "{}",
                serde_json::json!({"source": source, "cell": cell.id(), "check": check})
            )?;
        }
    }
    if failures > 0 {
        return Err(format!("{failures} verification outcomes failed").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_cell;

    #[test]
    fn runtime_matches_const_contract_on_every_scaled_workload() -> Result<()> {
        for (source, cell) in small_cells(16, Grid::OffGrid)? {
            let runtime = Carrier::for_cell(cell)
                .iter()
                .copied()
                .find(|carrier| carrier.arm_name() == "gf2-runtime")
                .unwrap_or_else(|| panic!("missing runtime arm on {}", source.id()));
            let scratch = tempfile::tempdir()?;
            let fixture = scratch.path().join("fixture");
            let expected = scratch.path().join("gf2");
            write_fixture(cell, &fixture)?;
            assert_eq!(
                check_gf2(Carrier::Quotient, cell, &fixture, &expected, None).outcome,
                Check::Eligible,
                "{}",
                source.id()
            );
            let checked = check_gf2(
                runtime,
                cell,
                &fixture,
                &scratch.path().join("runtime"),
                Some(&expected),
            );
            let spec = cell.field.spec();
            if spec.p == 2 && spec.degree > u128::BITS as usize {
                assert!(matches!(checked.outcome, Check::Ineligible { .. }));
            } else {
                assert_eq!(checked.outcome, Check::Eligible, "{}", source.id());
            }
        }
        Ok(())
    }

    #[test]
    fn tower_matches_quotient_contract_on_every_scaled_workload() -> Result<()> {
        for (source, cell) in small_cells(16, Grid::OffGrid)?
            .into_iter()
            .filter(|(_, cell)| cell.field.has_tower())
        {
            let scratch = tempfile::tempdir()?;
            let fixture = scratch.path().join("fixture");
            let quotient = scratch.path().join("quotient");
            let tower = scratch.path().join("tower");
            write_fixture(cell, &fixture)?;
            for check in [
                check_gf2(Carrier::Quotient, cell, &fixture, &quotient, None),
                check_gf2(Carrier::Tower, cell, &fixture, &tower, Some(&quotient)),
            ] {
                assert_eq!(
                    check.outcome,
                    Check::Eligible,
                    "{} on {}",
                    check.arm.0,
                    source.id()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn scaled_workloads_preserve_every_dense_source_and_regime() {
        assert!(small_cells(0, Grid::Frozen).is_err());
        assert!(small_cells(15, Grid::Frozen).is_err());
        let scaled: Vec<_> = small_cells(16, Grid::Frozen)
            .unwrap()
            .into_iter()
            .filter(|(_, cell)| !matches!(cell.regime, Regime::RowWeight(_)))
            .collect();
        assert_eq!(scaled.len(), 98);
        for (source, cell) in scaled {
            assert_eq!(cell.rows, 16);
            assert_eq!(cell.cols, if source.cols > source.rows { 32 } else { 16 });
            assert_eq!(cell.field, source.field);
            assert_eq!(cell.operation, source.operation);
            assert_eq!(
                cell.regime,
                if matches!(source.regime, Regime::Rank(_)) {
                    Regime::Rank(8)
                } else {
                    source.regime
                }
            );
        }
    }
    #[test]
    fn scaled_sparse_workloads_cover_every_field_and_operation() {
        let scaled = small_cells(8, Grid::Frozen).unwrap();
        let sparse: Vec<_> = scaled
            .iter()
            .filter(|(_, cell)| matches!(cell.regime, Regime::RowWeight(_)))
            .collect();
        assert_eq!(sparse.len(), 56);
        for (source, cell) in sparse {
            assert_eq!(cell.field, source.field);
            assert_eq!(cell.operation, source.operation);
            assert_eq!(cell.rows, 8);
            assert_eq!(cell.cols, if source.cols > source.rows { 16 } else { 8 });
            let Regime::RowWeight(weight) = cell.regime else {
                unreachable!()
            };
            assert!(weight <= cell.cols);
        }
    }

    #[test]
    fn cancellation_witness_has_empty_rows_and_sorted_nonzero_output() {
        for &field in crate::Field::ALL {
            let scratch = tempfile::tempdir().unwrap();
            let cell = Cell {
                field,
                operation: Operation::SparseMatmul,
                rows: 8,
                cols: 8,
                regime: Regime::RowWeight(2),
            };
            crate::grid::dispatch(
                field,
                CancellationFixture {
                    cell,
                    dir: scratch.path(),
                },
            )
            .unwrap();
            let output = scratch.path().join("output");
            run_cell(cell, scratch.path(), &output, Some(1), Duration::ZERO).unwrap();
            assert!(check::validate(cell, scratch.path(), &output, None).is_ok());
            let words = |name| {
                fs::read(output.join(name))
                    .unwrap()
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&bytes| u64::from_le_bytes(bytes))
                    .collect::<Vec<_>>()
            };
            assert_eq!(words("C.offsets.bin"), [0, 0, 0, 0, 2, 2, 2, 2, 2]);
            assert_eq!(words("C.cols.bin"), [0, 2]);
        }
    }

    #[test]
    fn verify_precheck_reports_the_listing_reason_before_invocation() -> Result<()> {
        let bytes = include_bytes!("../../arms.json");
        let mut arms: Vec<serde_json::Value> = serde_json::from_slice(bytes)?;
        arms.retain(|arm| {
            arm["name"] == "linbox-toomcook-int64-agreed-streaming-sequential-system"
        });
        assert_eq!(arms.len(), 1);
        let scratch = tempfile::tempdir()?;
        arms[0]["command"] = serde_json::json!([scratch.path().join("absent")]);
        let bytes = serde_json::to_vec(&arms)?;
        let [mut arm] = arm_configs(&bytes)?.try_into().expect("single test arm");
        arm.command[0] = "/bin/false".into();
        let variant = reference_variant(&arm);
        assert_eq!(variant.unavailable, None);
        let cell = Cell {
            field: crate::Field::P62D2,
            operation: Operation::Gemm,
            rows: 8,
            cols: 8,
            regime: Regime::Rank(4),
        };
        let checked = reference_check(
            &arm,
            &variant,
            cell,
            Path::new("unused"),
            Path::new("unused"),
            Some(Path::new("unused")),
            "",
        );
        let mut output = Vec::new();
        draw::run(Some("gfpn-d34-test"), true, &bytes, &mut output)?;
        let rows: Vec<serde_json::Value> = std::str::from_utf8(&output)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        let row = rows
            .iter()
            .find(|row| row["stratum"]["prime_bits"] == 62 && row["stratum"]["min_degree"] == 2)
            .unwrap();
        assert_eq!(row["capability"], "excluded");
        assert!(matches!(checked.outcome, Check::Ineligible { .. }));
        assert_eq!(serde_json::to_value(checked.outcome)?, row["outcome"]);
        Ok(())
    }

    #[test]
    #[ignore = "slow: reference_check runs each stub under its real wall deadline; set GF2_BENCH=1"]
    fn check_only_uses_the_same_payload_and_failure_contract() {
        if !matches!(std::env::var("GF2_BENCH"), Ok(ref v) if v != "0") {
            eprintln!(
                "SKIP check_only_uses_the_same_payload_and_failure_contract: real wall \
                 deadline — set GF2_BENCH=1 to run it"
            );
            return;
        }
        let h = super::super::tests::Harness::new(Operation::Gemm);
        for (behavior, status) in [
            ("good", "eligible"),
            ("corrupt", "mismatch"),
            ("fail", "failed"),
            ("ineligible", "ineligible"),
        ] {
            let variant = h.stub(behavior, behavior, &[1]);
            let arm = ArmConfig {
                name: variant.name.clone(),
                command: variant.command.clone(),
                denominator: variant.denominator,
                pairs: None,
                budgets: None,
                rules: Vec::new(),
            };
            let checked = reference_check(
                &arm,
                &variant,
                h.cell,
                &h.fixture,
                &h.root.path().join(behavior),
                Some(&h.template),
                &h.cpus.affinity(Budget::OneCore),
            );
            assert_eq!(
                serde_json::to_value(checked).unwrap()["outcome"]["status"],
                status
            );
            assert_eq!(
                fs::read_to_string(h.root.path().join(format!("{behavior}.py.count"))).unwrap(),
                "1"
            );
        }
    }
}

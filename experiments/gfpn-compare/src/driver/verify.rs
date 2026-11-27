use super::*;
use crate::{run_cell, write_fixture, Regime};

fn small_dense(order: usize) -> Result<Vec<(Cell, Cell)>> {
    if order == 0 || !order.is_multiple_of(8) {
        return Err("verify order must be a positive multiple of 8 (degree-8 regime)".into());
    }
    cells()
        .into_iter()
        .filter(|cell| !matches!(cell.regime, Regime::RowWeight(_)))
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
            cell.validate()?;
            Ok((source, cell))
        })
        .collect()
}

fn reference_check(
    variant: &Variant,
    cell: Cell,
    fixture: &Path,
    out: &Path,
    expected: &Path,
    cpus: &str,
) -> CheckedArm {
    let mut workers = None;
    let outcome = if let Some(reason) = &variant.unavailable {
        Check::Ineligible {
            reason: reason.clone(),
        }
    } else {
        match invoke(
            variant,
            cell,
            fixture,
            out,
            0,
            cpus,
            Instant::now() + Duration::from_secs(60),
        ) {
            Ok(Err(reason)) => Check::Ineligible { reason },
            Err(error) => Check::Failed {
                reason: error.to_string(),
            },
            Ok(Ok(time)) => {
                workers = time.workers;
                match check::validate(cell, fixture, out, Some(expected)) {
                    Ok(()) => Check::Eligible,
                    Err(check::Problem::Mismatch(location)) => Check::Mismatch { location },
                    Err(check::Problem::Invalid(reason)) => Check::Failed { reason },
                }
            }
        }
    };
    CheckedArm {
        arm: variant.name.clone(),
        outcome,
        workers,
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn main(args: &[String]) -> Result<()> {
    let mut order = None;
    let mut selected = None;
    for pair in args.chunks(2) {
        let [key, value] = pair else {
            return Err("verify expects --order N [--arm NAME]".into());
        };
        match key.as_str() {
            "--order" if order.is_none() => order = Some(value.parse::<usize>()?),
            "--arm" if selected.is_none() => selected = Some(value),
            _ => return Err("verify expects --order N [--arm NAME]".into()),
        }
    }
    let cells = small_dense(order.ok_or("verify requires --order N")?)?;
    let root = RepositoryRoot::containing(&std::env::current_dir()?)?;
    let mut arms = arm_configs(&fs::read(
        root.resolve(&"experiments/gfpn-compare/arms.json".parse()?),
    )?)?;
    if let Some(name) = selected {
        arms.retain(|arm| &arm.name.0 == name);
        if arms.is_empty() {
            return Err(format!("unknown arm: {name}").into());
        }
    }
    let scratch = Scratch(std::env::temp_dir().join(format!(
            "gfpn-verify-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        )));
    fs::create_dir(&scratch.0)?;
    let affinity = CpuSet::current()?.affinity(Budget::OneCore);
    let mut failures = 0;
    for (source, cell) in cells {
        let workspace = scratch.0.join("unit");
        if workspace.exists() {
            fs::remove_dir_all(&workspace)?;
        }
        fs::create_dir(&workspace)?;
        let fixture = workspace.join("fixture");
        let expected = workspace.join("gf2");
        write_fixture(cell, &fixture)?;
        let gf2 = run_cell(cell, &fixture, &expected, Some(1), Duration::ZERO)
            .map_err(|error| error.to_string())
            .and_then(|_| {
                check::validate(cell, &fixture, &expected, None).map_err(|error| match error {
                    check::Problem::Mismatch(reason) | check::Problem::Invalid(reason) => reason,
                })
            });
        let gf2_check = CheckedArm {
            arm: ArmName("gf2".into()),
            workers: Some(1),
            outcome: match &gf2 {
                Ok(()) => Check::Eligible,
                Err(reason) => Check::Failed {
                    reason: reason.clone(),
                },
            },
        };
        let mut checks = vec![gf2_check];
        for (index, arm) in arms.iter().enumerate() {
            let variant = Variant {
                name: arm.name.clone(),
                reference: Some(arm.name.clone()),
                command: arm.command.clone(),
                workers: Some(1),
                denominator: arm.denominator,
                unavailable: if !Path::new(&arm.command[0]).is_file() {
                    Some("absent".into())
                } else if arm.libraries.iter().any(|path| !path.is_file()) {
                    Some("absent library".into())
                } else {
                    None
                },
            };
            checks.push(if gf2.is_ok() {
                reference_check(
                    &variant,
                    cell,
                    &fixture,
                    &workspace.join(format!("arm-{index}")),
                    &expected,
                    &affinity,
                )
            } else {
                CheckedArm {
                    arm: arm.name.clone(),
                    workers: None,
                    outcome: Check::Failed {
                        reason: "gf2 failed its check; comparison unavailable".into(),
                    },
                }
            });
        }
        for check in checks {
            if matches!(check.outcome, Check::Mismatch { .. } | Check::Failed { .. }) {
                failures += 1;
            }
            println!(
                "{}",
                serde_json::json!({"source": source.id(), "cell": cell.id(), "check": check})
            );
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
    #[test]
    fn scaled_workloads_preserve_every_dense_source_and_regime() {
        assert!(small_dense(0).is_err());
        assert!(small_dense(15).is_err());
        let scaled = small_dense(16).unwrap();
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
    fn check_only_uses_the_same_payload_and_failure_contract() {
        let h = super::super::tests::Harness::new(Operation::Gemm);
        for (behavior, status) in [
            ("good", "eligible"),
            ("corrupt", "mismatch"),
            ("fail", "failed"),
            ("ineligible", "ineligible"),
        ] {
            let variant = h.stub(behavior, behavior, &[1]);
            let checked = reference_check(
                &variant,
                h.cell,
                &h.fixture,
                &h.root.path().join(behavior),
                &h.template,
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

//! Reading mode: the smallest reference median per cell and budget across logs.

use super::*;

/// The smallest reference median one cell and budget recorded across the logs.
#[derive(Debug, PartialEq)]
pub(super) struct Minimum {
    pub(super) cell: Cell,
    pub(super) budget: Budget,
    pub(super) median_ns: f64,
    pub(super) arm: ArmName,
    pub(super) log: PathBuf,
}

/// Reads each log, checks that every record names the same reference builds and
/// returns the smallest median of any reference arm of each complete unit,
/// ordered by cell identifier and budget. Equal medians keep the earlier log.
pub(super) fn minima(logs: &[PathBuf]) -> Result<Vec<Minimum>> {
    let mut builds: Option<(&Path, BTreeMap<ArmName, ReferenceIdentity>)> = None;
    let mut best: BTreeMap<(String, bool), Minimum> = BTreeMap::new();
    for path in logs {
        let events: Vec<Event> = ExecutionLog::read(path)?;
        let mut seen = false;
        for event in &events {
            let references = match event {
                Event::Run { identity, .. } => {
                    seen = true;
                    &identity.references
                }
                Event::Unit { unit } => &unit.identity.references,
                _ => continue,
            };
            match &builds {
                None => builds = Some((path, references.clone())),
                Some((first, expected)) if expected != references => {
                    return Err(format!(
                        "reference build identities of {} and {} differ",
                        first.display(),
                        path.display()
                    )
                    .into());
                }
                Some(_) => {}
            }
        }
        if !seen {
            return Err(format!("{} has no run record", path.display()).into());
        }
        let (_, references) = builds.as_ref().expect("a run record sets the builds");
        for event in events {
            let Event::Unit { unit } = event else {
                continue;
            };
            if !unit.complete || unit.failure.is_some() {
                continue;
            }
            for (arm, &median_ns) in &unit.medians_ns {
                let base = ArmName(arm.0.split('/').next().unwrap_or_default().into());
                if !references.contains_key(&base) {
                    continue;
                }
                let key = (unit.cell.id(), unit.budget == Budget::CoreSet);
                if best.get(&key).is_none_or(|kept| median_ns < kept.median_ns) {
                    best.insert(
                        key,
                        Minimum {
                            cell: unit.cell,
                            budget: unit.budget,
                            median_ns,
                            arm: arm.clone(),
                            log: path.clone(),
                        },
                    );
                }
            }
        }
    }
    Ok(best.into_values().collect())
}

/// Writes one tab-separated line per cell and budget to `out`: cell, budget, median in
/// milliseconds, configuration and log.
pub(super) fn main(args: &[String], out: &mut dyn Write) -> Result<()> {
    if args.is_empty() {
        return Err("usage: gfpn-compare minimum LOG...".into());
    }
    let logs: Vec<PathBuf> = args.iter().map(PathBuf::from).collect();
    for m in minima(&logs)? {
        writeln!(
            out,
            "{}\t{}\t{:.6}\t{}\t{}",
            m.cell.id(),
            serde_json::to_value(m.budget)?.as_str().unwrap_or_default(),
            m.median_ns / 1e6,
            m.arm.0,
            m.log.display()
        )?;
    }
    Ok(())
}

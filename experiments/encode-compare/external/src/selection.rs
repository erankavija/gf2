//! Pinned external-baseline selection campaign (@/issue/9b8ba003).

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use encode_compare::cutover::harness::{self, Arm, Cell, ConfigurationLabel, Workload};
use experiments_common::{
    publish_atomic, ExecutionLog, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord,
    Sha256Digest,
};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

mod string_value {
    use std::fmt::Display;
    use std::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<T: Display, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub(super) fn deserialize<'de, T, D>(deserializer: D) -> std::result::Result<T, D::Error>
    where
        T: FromStr,
        T::Err: Display,
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RunMode {
    Indication,
    Window,
}

impl std::fmt::Display for RunMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Indication => "indication",
            Self::Window => "window",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Candidate {
    Bchlib,
    Aff3ct,
    M4ri,
    Itpp,
}

const CANDIDATES: [Candidate; 4] = [
    Candidate::Bchlib,
    Candidate::Aff3ct,
    Candidate::M4ri,
    Candidate::Itpp,
];

impl Candidate {
    fn token(self) -> &'static str {
        match self {
            Self::Bchlib => "bchlib",
            Self::Aff3ct => "aff3ct",
            Self::M4ri => "m4ri",
            Self::Itpp => "itpp",
        }
    }

    fn arm(self, cell: &Cell) -> Box<dyn Arm> {
        match self {
            Self::Bchlib => Box::new(super::cutover::Bchlib),
            Self::Aff3ct => Box::new(super::cutover::Aff3ct),
            Self::Itpp => Box::new(super::itpp::Itpp),
            Self::M4ri => Box::new(super::cutover::M4ri {
                generators: harness::ROWS
                    .iter()
                    .map(|row| {
                        if cell.workload == Workload::W2 && row == cell.row {
                            encode_compare::cutover::current::generator_coefficients(row)
                        } else {
                            Vec::new()
                        }
                    })
                    .collect(),
            }),
        }
    }

    fn supports(self, cell: &Cell) -> bool {
        match self {
            Self::Bchlib => cell.workload == Workload::W1 && cell.row.k.is_multiple_of(8),
            Self::Aff3ct => true,
            Self::M4ri => cell.workload == Workload::W2,
            Self::Itpp => cell.workload == Workload::W1 && (cell.row.n + 1).is_power_of_two(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Unit {
    #[serde(with = "string_value")]
    cell: Cell,
    candidate: Candidate,
    round: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sample {
    #[serde(with = "string_value")]
    configuration: ConfigurationLabel,
    calls: u64,
    seconds: f64,
    output_digest: Option<u64>,
    skip: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CellConfiguration {
    #[serde(with = "string_value")]
    id: Cell,
    m: usize,
    primitive: u64,
    t: usize,
    n: usize,
    k: usize,
    batch: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct Configuration {
    cells: Vec<CellConfiguration>,
    candidates: [Candidate; 4],
    rounds: usize,
    unit_timeout_seconds: usize,
    minimum_repetition_seconds: f64,
    warmup_calls: usize,
    workers: usize,
    mode: RunMode,
    /// Actual process affinity, not just a requested core list.
    affinity: String,
    hostname: String,
    kernel: String,
    governors: BTreeMap<String, String>,
    /// Native shims and bchlib builds are part of RunRecord's executable hash.
    /// Static AFF3CT archive and every mapped shared library are also pinned.
    libraries: BTreeMap<PathBuf, Sha256Digest>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Start {
        record: Box<RunRecord>,
        configuration: Configuration,
    },
    Completed {
        unit: Unit,
        samples: Vec<Sample>,
        wall_seconds: f64,
    },
    Failed {
        unit: Unit,
        status: Option<i32>,
        stderr: String,
        stdout: String,
        wall_seconds: f64,
    },
}

fn number(name: &str, default: usize) -> Result<usize> {
    let value = match std::env::var(name) {
        Ok(value) => value.parse()?,
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => return Err(error.into()),
    };
    if value == 0 {
        return Err(format!("{name} must be positive").into());
    }
    Ok(value)
}

fn mapped_libraries() -> Result<BTreeMap<PathBuf, Sha256Digest>> {
    let mut libraries = BTreeMap::new();
    for line in fs::read_to_string("/proc/self/maps")?.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() >= 6 && fields[1].contains('x') && fields[5].contains(".so") {
            let path = fs::canonicalize(fields[5])?;
            libraries.insert(path.clone(), Sha256Digest::of_file(&path)?);
        }
    }
    for (variable, library) in [
        ("GF2_M4RI_ROOT", "libm4ri.so"),
        ("GF2_ITPP_ROOT", "libitpp.so"),
    ] {
        let path = fs::canonicalize(
            Path::new(&std::env::var(variable)?)
                .join("lib")
                .join(library),
        )?;
        if !libraries.contains_key(&path) {
            return Err(format!("{library} from {variable} is not the loaded library").into());
        }
    }
    let archive = fs::canonicalize(
        Path::new(&std::env::var("GF2_AFF3CT_ROOT")?).join("build/lib/libaff3ct-4.7.0.a"),
    )?;
    libraries.insert(archive.clone(), Sha256Digest::of_file(&archive)?);
    Ok(libraries)
}

fn configuration(mode: RunMode) -> Result<Configuration> {
    if !cfg!(gf2_m4ri) || !cfg!(gf2_itpp) {
        return Err("selection requires a build with GF2_M4RI_ROOT and GF2_ITPP_ROOT".into());
    }
    for variable in [
        "RAYON_NUM_THREADS",
        "OMP_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
        "MKL_NUM_THREADS",
    ] {
        if std::env::var(variable).as_deref() != Ok("1") {
            return Err(format!("{variable} must be 1; use selection.sh").into());
        }
    }
    let filters = std::env::var("SELECTION_CELLS").unwrap_or_default();
    if mode == RunMode::Window && !filters.is_empty() {
        return Err("window selection measures the full contract; unset SELECTION_CELLS".into());
    }
    let prefixes: Vec<_> = filters.split(',').filter(|s| !s.is_empty()).collect();
    let cells: Vec<_> = harness::all_cells()
        .into_iter()
        .filter(|cell| {
            prefixes.is_empty() || prefixes.iter().any(|prefix| cell.id().starts_with(*prefix))
        })
        .map(|cell| CellConfiguration {
            id: cell,
            m: cell.row.m,
            primitive: cell.row.prim,
            t: cell.row.t,
            n: cell.row.n,
            k: cell.row.k,
            batch: cell.batch,
        })
        .collect();
    if cells.is_empty() {
        return Err("no selected cells".into());
    }
    let status = fs::read_to_string("/proc/self/status")?;
    let affinity = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or("cannot observe process affinity")?
        .trim()
        .to_owned();
    let mut governors = BTreeMap::new();
    for entry in fs::read_dir("/sys/devices/system/cpu")? {
        let entry = entry?;
        if let Ok(governor) = fs::read_to_string(entry.path().join("cpufreq/scaling_governor")) {
            governors.insert(
                entry.file_name().to_string_lossy().into_owned(),
                governor.trim().to_owned(),
            );
        }
    }
    Ok(Configuration {
        cells,
        candidates: CANDIDATES,
        rounds: number("SELECTION_ROUNDS", 7)?,
        unit_timeout_seconds: number("SELECTION_UNIT_TIMEOUT_S", 3600)?,
        minimum_repetition_seconds: harness::MIN_REP_SECONDS,
        warmup_calls: 2,
        workers: 1,
        mode,
        affinity,
        hostname: fs::read_to_string("/proc/sys/kernel/hostname")?
            .trim()
            .to_owned(),
        kernel: fs::read_to_string("/proc/sys/kernel/osrelease")?
            .trim()
            .to_owned(),
        governors,
        libraries: mapped_libraries()?,
    })
}

fn units(configuration: &Configuration) -> Vec<Unit> {
    let mut units = Vec::new();
    for round in 1..=configuration.rounds {
        for cell in &configuration.cells {
            for slot in 0..CANDIDATES.len() {
                units.push(Unit {
                    cell: cell.id,
                    candidate: CANDIDATES[(slot + round - 1) % CANDIDATES.len()],
                    round,
                });
            }
        }
    }
    units
}

fn replay(events: Vec<Event>, record: &RunRecord) -> Result<BTreeMap<Unit, Vec<Sample>>> {
    let mut completed = BTreeMap::new();
    for event in events {
        match event {
            Event::Start {
                record: previous, ..
            } => {
                // A revision is only a rebuild pointer. It never invalidates evidence.
                if previous.identity != record.identity {
                    return Err("campaign identity changed; use another run directory".into());
                }
            }
            Event::Completed { unit, samples, .. } => {
                completed.insert(unit, samples);
            }
            Event::Failed { .. } => {}
        }
    }
    Ok(completed)
}

fn run() -> Result<bool> {
    let usage = "usage: selection window|indication <run-directory>";
    let mode = match std::env::args().nth(2).as_deref() {
        Some("window") => RunMode::Window,
        Some("indication") => RunMode::Indication,
        _ => return Err(usage.into()),
    };
    let directory = PathBuf::from(std::env::args().nth(3).ok_or(usage)?);
    let root = RepositoryRoot::containing(&std::env::current_dir()?)?;
    let configuration = configuration(mode)?;
    let configuration_bytes = serde_json::to_vec_pretty(&configuration)?;
    let record = RunRecord::observe(
        &root,
        Sha256Digest::of(&configuration_bytes),
        harness::SEED,
        RngIdentity {
            algorithm: RngAlgorithm::SplitMix64,
            version: "encode-compare::cutover::harness::messages".to_owned(),
        },
    )?;
    // Run directories live in the ignored target tree, or outside the repository.
    // This prevents a caller from accidentally writing campaign evidence to source.
    let repository = root
        .resolve(&"Cargo.toml".parse()?)
        .parent()
        .ok_or("repository root")?
        .to_path_buf();
    let absolute = if directory.is_absolute() {
        directory
    } else {
        std::env::current_dir()?.join(directory)
    };
    let output_parent = absolute.parent().ok_or("run directory needs a parent")?;
    experiments_common::create_durable(output_parent)?;
    let absolute = fs::canonicalize(output_parent)?
        .join(absolute.file_name().ok_or("run directory needs a name")?);
    if absolute.starts_with(&repository) && !absolute.starts_with(repository.join("target")) {
        return Err("run output must be outside the source tree (target/ is allowed)".into());
    }
    let log_path = absolute.join("execution.jsonl");
    let mut log = ExecutionLog::open(&log_path)?;
    let mut completed = replay(ExecutionLog::read(&log_path)?, &record)?;
    let planned = units(&configuration);
    let limit = number("SELECTION_MAX_UNITS", usize::MAX)?;
    let rounds = configuration.rounds;
    let mode = configuration.mode;
    let host = configuration.hostname.clone();
    let timeout = configuration.unit_timeout_seconds.to_string();
    println!("# {mode}; host {host}; harness experiments/encode-compare/selection.sh");
    println!(
        "# configuration sha256 {}; executable sha256 {}; seed {:#x}; SplitMix64; 1 worker",
        record.identity.configuration_sha256,
        record.identity.executable_sha256,
        harness::SEED
    );
    println!(
        "# cores {}; {rounds} rounds; unit timeout {timeout} s; log {}",
        configuration.affinity,
        log_path.display()
    );
    // Publishing derived files never replaces or truncates the execution log.
    publish_atomic(&absolute.join("configuration.json"), &configuration_bytes)?;
    publish_atomic(
        &absolute.join("record.json"),
        &serde_json::to_vec_pretty(&record)?,
    )?;
    log.append(&Event::Start {
        record: Box::new(record),
        configuration,
    })?;
    let started = Instant::now();
    let mut executed = 0;
    for unit in &planned {
        if completed.contains_key(unit) {
            continue;
        }
        if executed == limit {
            break;
        }
        eprintln!(
            "selection round {} {} {}",
            unit.round,
            unit.cell,
            unit.candidate.token()
        );
        let start = Instant::now();
        let output = Command::new("timeout")
            .args(["--signal=TERM", "--kill-after=5s", &timeout])
            .arg(std::env::current_exe()?)
            .args(["selection-unit", unit.candidate.token()])
            .arg(unit.cell.to_string())
            .output()?;
        let wall_seconds = start.elapsed().as_secs_f64();
        if !output.status.success() {
            log.append(&Event::Failed {
                unit: unit.clone(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                wall_seconds,
            })?;
            return Err(format!(
                "unit failed ({:?}); retained in {}; resume retries it",
                output.status,
                log_path.display()
            )
            .into());
        }
        let samples: Vec<Sample> = serde_json::from_slice(&output.stdout)?;
        log.append(&Event::Completed {
            unit: unit.clone(),
            samples: samples.clone(),
            wall_seconds,
        })?;
        completed.insert(unit.clone(), samples);
        executed += 1;
    }
    println!(
        "# completed {}/{} units; this invocation {executed} units in {:.3} s",
        completed.len(),
        planned.len(),
        started.elapsed().as_secs_f64()
    );
    let table = format!(
        "# {mode}; host {host}; harness experiments/encode-compare/selection.sh\n\nConfiguration sha256 {}; executable sha256 {}; seed {:#x}; SplitMix64; 1 worker; {rounds} rounds.\n\n{}",
        Sha256Digest::of(&configuration_bytes),
        Sha256Digest::of_file(Path::new("/proc/self/exe"))?,
        harness::SEED,
        summarize(&planned, &completed, rounds)?
    );
    print!("{table}");
    publish_atomic(&absolute.join("table.md"), table.as_bytes())?;
    Ok(completed.len() == planned.len())
}

pub(super) fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(75),
        Err(error) => {
            eprintln!("selection: {error}");
            std::process::exit(1);
        }
    }
}

fn measure(candidate: Candidate, cell: &Cell) -> Result<Vec<Sample>> {
    let arm = candidate.arm(cell);
    let messages = harness::messages(
        cell.row,
        if cell.workload == Workload::W1 {
            cell.batch
        } else {
            0
        },
    );
    let mut samples = Vec::new();
    for prepared in arm.configs(cell, &messages) {
        let mut config = match prepared {
            Ok(config) => config,
            Err((configuration, reason)) => {
                samples.push(Sample {
                    configuration,
                    calls: 0,
                    seconds: 0.0,
                    output_digest: None,
                    skip: Some(reason),
                });
                continue;
            }
        };
        // First touch and workspace preparation are outside steady-state timing.
        // W2's call still allocates a fresh matrix on every repetition.
        config.call();
        config.call();
        let output_digest = config.output_digest();
        let start = Instant::now();
        let mut calls = 0;
        loop {
            config.call();
            calls += 1;
            if start.elapsed().as_secs_f64() >= harness::MIN_REP_SECONDS {
                break;
            }
        }
        let seconds = start.elapsed().as_secs_f64();
        let final_digest = config.output_digest();
        if output_digest != final_digest {
            return Err(format!(
                "{} output changed within unit: {output_digest:016x} -> {final_digest:016x}",
                config.label()
            )
            .into());
        }
        samples.push(Sample {
            configuration: config.label(),
            calls,
            seconds,
            output_digest: Some(output_digest),
            skip: None,
        });
    }
    if samples.is_empty() {
        samples.push(Sample {
            configuration: candidate.token().into(),
            calls: 0,
            seconds: 0.0,
            output_digest: None,
            skip: Some("no survey route for this workload".to_owned()),
        });
    }
    if candidate.supports(cell) && samples.iter().all(|sample| sample.skip.is_some()) {
        return Err(format!("all configurations rejected supported cell {}", cell.id()).into());
    }
    Ok(samples)
}

pub(super) fn unit_main() {
    let result = (|| -> Result<()> {
        let token = std::env::args().nth(2).ok_or("candidate required")?;
        let candidate = CANDIDATES
            .into_iter()
            .find(|candidate| candidate.token() == token)
            .ok_or("unknown candidate")?;
        let cell: Cell = std::env::args().nth(3).ok_or("cell required")?.parse()?;
        serde_json::to_writer(io::stdout(), &measure(candidate, &cell)?)?;
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("selection unit: {error}");
        std::process::exit(1);
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

fn summarize(
    planned: &[Unit],
    completed: &BTreeMap<Unit, Vec<Sample>>,
    rounds: usize,
) -> Result<String> {
    use std::fmt::Write;
    let mut table = String::new();
    let mut invalid = false;
    for cell in harness::all_cells() {
        let id = cell;
        if !planned.iter().any(|unit| unit.cell == id) {
            continue;
        }
        table.push_str("\n| cell | candidate | configuration | rounds | median Mb/s | min..max Mb/s | status |\n|---|---|---|---|---|---|---|\n");
        let mut best = Vec::new();
        let mut comparable_digests = BTreeSet::new();
        let complete = planned
            .iter()
            .filter(|unit| unit.cell == id)
            .all(|unit| completed.contains_key(unit));
        for candidate in CANDIDATES {
            let mut configurations: BTreeMap<ConfigurationLabel, Vec<&Sample>> = BTreeMap::new();
            for (_, samples) in completed
                .iter()
                .filter(|(unit, _)| unit.cell == id && unit.candidate == candidate)
            {
                for sample in samples {
                    configurations
                        .entry(sample.configuration.clone())
                        .or_default()
                        .push(sample);
                }
            }
            let mut fastest: Option<(f64, ConfigurationLabel)> = None;
            for (label, samples) in configurations {
                let mut rates: Vec<_> = samples
                    .iter()
                    .filter(|sample| sample.skip.is_none())
                    .map(|sample| cell.work() * sample.calls as f64 / sample.seconds / 1e6)
                    .collect();
                let digests: BTreeSet<_> = samples
                    .iter()
                    .filter_map(|sample| sample.output_digest)
                    .collect();
                if rates.is_empty() {
                    let skips: BTreeSet<_> = samples
                        .iter()
                        .filter_map(|sample| sample.skip.as_deref())
                        .collect();
                    writeln!(
                        table,
                        "| {id} | {} | {label} | 0 | - | - | skipped: {} |",
                        candidate.token(),
                        skips.into_iter().collect::<Vec<_>>().join("; ")
                    )?;
                    continue;
                }
                let valid = digests.len() == 1;
                invalid |= !valid;
                if candidate != Candidate::Itpp {
                    comparable_digests.extend(digests);
                }
                let rate = median(&mut rates);
                let status = if !valid {
                    "output differs"
                } else if rates.len() != rounds {
                    "incomplete"
                } else if candidate == Candidate::Itpp {
                    "equal shape"
                } else {
                    "bit-exact group"
                };
                writeln!(
                    table,
                    "| {id} | {} | {label} | {} | {rate:.6} | {:.6}..{:.6} | {status} |",
                    candidate.token(),
                    rates.len(),
                    rates[0],
                    rates[rates.len() - 1]
                )?;
                if valid
                    && rates.len() == rounds
                    && fastest.as_ref().is_none_or(|(best, _)| rate > *best)
                {
                    fastest = Some((rate, label));
                }
            }
            if let Some((rate, label)) = fastest {
                best.push((rate, candidate, label));
            } else if complete && candidate.supports(&cell) {
                invalid = true;
                writeln!(
                    table,
                    "\nNo complete timed configuration for {} at {id}.\n",
                    candidate.token()
                )?;
            }
        }
        if comparable_digests.len() > 1 {
            invalid = true;
            writeln!(
                table,
                "\nOutput disagreement among same-code candidates at {id}.\n"
            )?;
        }
        best.sort_by(|a, b| b.0.total_cmp(&a.0));
        if complete && !invalid && !best.is_empty() {
            let (rate, candidate, label) = &best[0];
            let margin = best.get(1).map_or_else(
                || "no other supported candidate".to_owned(),
                |(next, other, _)| format!("{:.3}x over {}", rate / next, other.token()),
            );
            writeln!(
                table,
                "\nFastest {id}: {} / {label}, {rate:.6} Mb/s, {margin}.\n",
                candidate.token()
            )?;
            if cell.workload == Workload::W2
                || cell.batch == *harness::BATCHES.last().expect("batch ladder")
            {
                writeln!(
                    table,
                    "Selection cell {:?}/{}: {} ({margin}).\n",
                    cell.workload,
                    cell.row.name,
                    candidate.token()
                )?;
            }
        }
    }
    if invalid {
        return Err(format!("output validation failed; execution log preserved\n{table}").into());
    }
    if completed.len() != planned.len() {
        table.push_str("\nCampaign incomplete; pending units remain.\n");
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_keys_and_modes_keep_their_json_strings() {
        for cell in harness::all_cells() {
            let legacy = serde_json::json!({
                "cell": cell.id(), "candidate": "itpp", "round": 1
            });
            let unit: Unit = serde_json::from_value(legacy.clone()).unwrap();
            assert_eq!(unit.cell, cell);
            assert_eq!(serde_json::to_value(&unit).unwrap(), legacy);
            let legacy = serde_json::json!({
                "id": cell.id(), "m": cell.row.m, "primitive": cell.row.prim,
                "t": cell.row.t, "n": cell.row.n, "k": cell.row.k, "batch": cell.batch
            });
            let configuration: CellConfiguration = serde_json::from_value(legacy.clone()).unwrap();
            assert_eq!(configuration.id, cell);
            assert_eq!(serde_json::to_value(&configuration).unwrap(), legacy);
        }
        for (mode, legacy) in [
            (RunMode::Indication, "\"indication\""),
            (RunMode::Window, "\"window\""),
        ] {
            assert_eq!(serde_json::to_string(&mode).unwrap(), legacy);
            assert_eq!(serde_json::from_str::<RunMode>(legacy).unwrap(), mode);
        }
        assert!(serde_json::from_str::<RunMode>("\"unknown\"").is_err());
        assert!(serde_json::from_value::<Unit>(serde_json::json!({
            "cell": "W1/unknown/B=1", "candidate": "itpp", "round": 1
        }))
        .is_err());
    }

    #[test]
    fn configuration_labels_keep_their_json_strings() {
        let legacy = serde_json::json!({
            "configuration": "BCH::encode systematic native batch (equal shape)",
            "calls": 1, "seconds": 0.2, "output_digest": 7, "skip": null
        });
        let sample: Sample = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(sample).unwrap(), legacy);
    }

    #[test]
    fn configuration_hash_input_keeps_its_bytes() {
        let legacy = r#"{
  "cells": [
    {
      "id": "W1/B2/B=4096",
      "m": 7,
      "primitive": 131,
      "t": 10,
      "n": 127,
      "k": 64,
      "batch": 4096
    }
  ],
  "candidates": [
    "bchlib",
    "aff3ct",
    "m4ri",
    "itpp"
  ],
  "rounds": 1,
  "unit_timeout_seconds": 3600,
  "minimum_repetition_seconds": 0.2,
  "warmup_calls": 2,
  "workers": 1,
  "mode": "indication",
  "affinity": "2-5",
  "hostname": "test",
  "kernel": "test",
  "governors": {},
  "libraries": {}
}"#;
        for legacy in [legacy.to_owned(), legacy.replace("indication", "window")] {
            let configuration: Configuration = serde_json::from_str(&legacy).unwrap();
            assert_eq!(
                serde_json::to_vec_pretty(&configuration).unwrap(),
                legacy.as_bytes()
            );
        }
    }

    fn sample(label: &str, seconds: f64, digest: u64) -> Sample {
        Sample {
            configuration: label.into(),
            calls: 1,
            seconds,
            output_digest: Some(digest),
            skip: None,
        }
    }

    fn small_plan(rounds: usize) -> Vec<Unit> {
        (1..=rounds)
            .flat_map(|round| {
                CANDIDATES.map(|candidate| Unit {
                    cell: "W1/B2/B=4096".parse().unwrap(),
                    candidate,
                    round,
                })
            })
            .collect()
    }

    fn small_completed(rounds: usize) -> BTreeMap<Unit, Vec<Sample>> {
        small_plan(rounds)
            .into_iter()
            .map(|unit| {
                let samples = match unit.candidate {
                    Candidate::Bchlib => vec![sample("runtime", 2.0, 7), sample("const", 1.0, 7)],
                    Candidate::Aff3ct => vec![sample("scalar", 4.0, 7), sample("inter", 3.0, 7)],
                    // IT++ is allowed its own polynomial, but must be stable.
                    Candidate::Itpp => vec![sample("native", 5.0, 99)],
                    Candidate::M4ri => vec![Sample {
                        configuration: "M4RI".into(),
                        calls: 0,
                        seconds: 0.0,
                        output_digest: None,
                        skip: Some("no W1 route".to_owned()),
                    }],
                };
                (unit, samples)
            })
            .collect()
    }

    #[test]
    fn selection_compares_each_candidates_fastest_complete_configuration() {
        let planned = small_plan(3);
        let completed = small_completed(3);
        let table = summarize(&planned, &completed, 3).unwrap();
        assert!(table.contains("Fastest W1/B2/B=4096: bchlib / const"));
        assert!(table.contains("3.000x over aff3ct"));
        assert!(table.contains("Selection cell W1/B2: bchlib"));
        assert!(table.contains("equal shape"));
        let mut partial = completed;
        partial.remove(&planned[0]);
        let table = summarize(&planned, &partial, 3).unwrap();
        assert!(!table.contains("Fastest "));
        assert!(table.contains("Campaign incomplete"));
    }

    #[test]
    fn output_changes_fail_without_suppressing_the_contradiction() {
        let planned = small_plan(2);
        let mut completed = small_completed(2);
        let changed = Unit {
            cell: planned[0].cell,
            candidate: Candidate::Itpp,
            round: 2,
        };
        completed.get_mut(&changed).unwrap()[0].output_digest = Some(100);
        assert!(summarize(&planned, &completed, 2)
            .unwrap_err()
            .to_string()
            .contains("output differs"));
        let mut completed = small_completed(2);
        for (unit, samples) in &mut completed {
            if unit.candidate == Candidate::Aff3ct {
                for sample in samples {
                    sample.output_digest = Some(8);
                }
            }
        }
        assert!(summarize(&planned, &completed, 2)
            .unwrap_err()
            .to_string()
            .contains("Output disagreement"));
    }

    #[test]
    fn resume_ignores_source_revision_retries_failures_and_checks_identity() {
        let root = RepositoryRoot::containing(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let record = RunRecord::observe(
            &root,
            Sha256Digest::of(b"config"),
            harness::SEED,
            RngIdentity {
                algorithm: RngAlgorithm::SplitMix64,
                version: "test".to_owned(),
            },
        )
        .unwrap();
        let unit = small_plan(1).remove(0);
        let accepted: Event = serde_json::from_value(serde_json::json!({
            "completed": {
                "unit": {"cell": "W1/B2/B=4096", "candidate": "bchlib", "round": 1},
                "samples": [{
                    "configuration": "const", "calls": 1, "seconds": 1.0,
                    "output_digest": 7, "skip": null
                }],
                "wall_seconds": 1.0
            }
        }))
        .unwrap();
        let failed = Event::Failed {
            unit: small_plan(1).remove(1),
            status: Some(124),
            stderr: "timeout".to_owned(),
            stdout: String::new(),
            wall_seconds: 1.0,
        };
        assert_eq!(
            replay(vec![accepted, failed], &record)
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            [&unit]
        );
        // A different rebuild pointer leaves the measured identity unchanged.
        let mut start = serde_json::json!({"start": {"record": &record, "configuration": {
            "cells": [], "candidates": CANDIDATES, "rounds": 1,
            "unit_timeout_seconds": 1, "minimum_repetition_seconds": 0.2,
            "warmup_calls": 2, "workers": 1, "mode": "indication", "affinity": "2-5",
            "hostname": "test", "kernel": "test", "governors": {}, "libraries": {}
        }}});
        start["start"]["record"]["source_revision"] = serde_json::json!("a".repeat(40));
        let event: Event = serde_json::from_value(start.clone()).unwrap();
        assert!(replay(vec![event], &record).is_ok());
        start["start"]["record"]["identity"]["seed"] = serde_json::json!(0);
        let event: Event = serde_json::from_value(start).unwrap();
        assert!(replay(vec![event], &record).is_err());
    }

    #[test]
    #[cfg(all(gf2_m4ri, gf2_itpp))]
    fn native_arms_agree_on_small_batches_and_materialization() {
        for cell in harness::all_cells().into_iter().filter(|cell| {
            (cell.workload == Workload::W1 && cell.batch <= 16)
                || (cell.workload == Workload::W2 && cell.row == &harness::ROWS[0])
        }) {
            let messages = harness::messages(
                cell.row,
                if cell.workload == Workload::W1 {
                    cell.batch
                } else {
                    0
                },
            );
            let mut same_code_digest = None;
            for candidate in CANDIDATES {
                let arm = candidate.arm(&cell);
                let mut timed = false;
                for prepared in arm.configs(&cell, &messages) {
                    let Ok(mut config) = prepared else {
                        continue;
                    };
                    timed = true;
                    config.call();
                    let first = config.output_digest();
                    config.call();
                    assert_eq!(
                        first,
                        config.output_digest(),
                        "{} {}",
                        cell.id(),
                        config.label()
                    );
                    if candidate != Candidate::Itpp {
                        assert_eq!(
                            *same_code_digest.get_or_insert(first),
                            first,
                            "{} {}",
                            cell.id(),
                            config.label()
                        );
                    }
                }
                assert_eq!(
                    timed,
                    candidate.supports(&cell),
                    "{} {}",
                    cell.id(),
                    candidate.token()
                );
            }
        }
    }
}

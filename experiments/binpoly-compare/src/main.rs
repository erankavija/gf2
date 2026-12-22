//! `binpoly-compare fixture <n> [<seed>]` writes a fixture to stdout.
//! `binpoly-compare arm <operation> <fixture>` is the gf2 arm.
//! `binpoly-compare run --operation OP --order N --stage DIR --experiment DIR
//! --out DIR [--mode window|indication] [--bound-s S] [--qualify-bound-s S] [--rounds R]
//! [--repeat-within F] [--qualify LIST] [--seed S] [--check]` qualifies and times one unit; see the
//! README.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::Instant;

use binpoly_compare::{
    coefficients, contenders, first_difference, median, parse_arms, parse_reply, read_fixture,
    rotation, write_fixture, Admission, Arm, Operation, Outcome, Reply, GF2,
};
use experiments_common::{
    ExecutionLog, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord, Sha256Digest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Thread variables every arm receives, so each runs one worker.
const ONE_WORKER: [&str; 5] = [
    "RAYON_NUM_THREADS",
    "OMP_NUM_THREADS",
    "OPENBLAS_NUM_THREADS",
    "MKL_NUM_THREADS",
    "BLIS_NUM_THREADS",
];

/// Libraries whose digests enter the configuration of a native arm.
const DIGESTED_LIBRARIES: [&str; 7] = [
    "libflint",
    "libntl",
    "libgivaro",
    "libopenblas",
    "libgmp",
    "libgf2x",
    "libblas",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Phase {
    /// Untimed check at a small order; excluded configurations run only here.
    Qualify,
    /// The gf2 call whose coefficients the unit's calls are checked against.
    Anchor,
    /// A timed round at the unit's order.
    Timed,
}

/// How a run's times are labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    Window,
    Indication,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Window => "window",
            Mode::Indication => "indication",
        }
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        [Mode::Window, Mode::Indication]
            .into_iter()
            .find(|mode| mode.as_str() == text)
            .ok_or_else(|| format!("unknown mode {text}"))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum Event {
    Run {
        mode: Mode,
        record: Box<RunRecord>,
        configuration: Value,
    },
    Call {
        phase: Phase,
        order: usize,
        arm: String,
        round: usize,
        outcome: Outcome,
        /// Absent in check mode and for anchors.
        ns: Option<u64>,
        coefficients_sha256: Option<Sha256Digest>,
        /// gf2's coefficients, kept so a resumed unit checks against them.
        coefficients: Option<String>,
    },
    Unit {
        medians_ns: BTreeMap<String, u64>,
        denominator: Option<String>,
        ratio: Option<f64>,
        complete: bool,
    },
}

struct Options {
    operation: Operation,
    order: usize,
    stage: String,
    experiment: PathBuf,
    out: PathBuf,
    bound_s: u64,
    qualify_bound_s: u64,
    rounds: usize,
    repeat_within: f64,
    qualify: Vec<usize>,
    seed: u64,
    check: bool,
    mode: Mode,
}

fn options(args: &[String]) -> Result<Options> {
    let mut values: HashMap<&str, &str> = HashMap::new();
    let mut check = false;
    let mut it = args.iter();
    while let Some(key) = it.next() {
        if key == "--check" {
            check = true;
            continue;
        }
        let allowed = [
            "--operation",
            "--order",
            "--stage",
            "--experiment",
            "--out",
            "--bound-s",
            "--qualify-bound-s",
            "--rounds",
            "--repeat-within",
            "--qualify",
            "--seed",
            "--mode",
        ];
        let key = allowed
            .iter()
            .find(|k| **k == key)
            .ok_or_else(|| format!("unknown option {key}"))?;
        let value = it
            .next()
            .ok_or_else(|| format!("missing value for {key}"))?;
        if values.insert(key, value).is_some() {
            return Err(format!("duplicate option {key}").into());
        }
    }
    let required = |key: &str| {
        values
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing {key}"))
    };
    let get = |key: &str, default: &'static str| values.get(key).copied().unwrap_or(default);
    let qualify = get("--qualify", "63,64,65")
        .split(',')
        .map(str::parse)
        .collect::<std::result::Result<Vec<usize>, _>>()?;
    let rounds: usize = get("--rounds", "5").parse()?;
    if rounds == 0 || qualify.contains(&0) {
        return Err("rounds and qualification orders must be positive".into());
    }
    let mode = match values.get("--mode") {
        Some(mode) => mode.parse()?,
        // A check logs no time.
        None if check => Mode::Indication,
        None => return Err("a timed run needs --mode window|indication".into()),
    };
    Ok(Options {
        operation: required("--operation")?.parse()?,
        order: required("--order")?.parse()?,
        stage: required("--stage")?.to_owned(),
        experiment: fs::canonicalize(required("--experiment")?)?,
        out: PathBuf::from(required("--out")?),
        bound_s: get("--bound-s", "600").parse()?,
        qualify_bound_s: get("--qualify-bound-s", "20").parse()?,
        rounds: if check { 1 } else { rounds },
        repeat_within: get("--repeat-within", "2").parse()?,
        qualify,
        seed: get("--seed", "12345").parse()?,
        check,
        mode,
    })
}

/// A command line of one arm, gf2 included.
struct Runner {
    name: String,
    command: Vec<String>,
    eligible: bool,
}

impl Runner {
    fn absent(&self) -> Option<&str> {
        self.command
            .iter()
            .find(|t| t.contains('/') && !Path::new(t).exists())
            .map(String::as_str)
    }

    /// Runs one call under the per-call bound and decides its outcome
    /// against `anchor` after the arm has exited.
    fn call(
        &self,
        operation: Operation,
        fixture: &Path,
        n: usize,
        bound_s: u64,
        anchor: Option<&str>,
    ) -> Result<(Outcome, Option<Reply>)> {
        if let Some(path) = self.absent() {
            return Ok((Outcome::Absent { path: path.into() }, None));
        }
        let mut command = Command::new("timeout");
        command
            .args(["--kill-after=10s", &format!("{bound_s}s")])
            .args(&self.command)
            .arg(operation.as_str())
            .arg(fixture)
            .stdin(Stdio::null());
        for variable in ONE_WORKER {
            command.env(variable, "1");
        }
        let output = command.output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().rev().find(|l| !l.trim().is_empty());
        let crash = |status: String| Outcome::Crash {
            detail: match last {
                Some(line) => format!("{status}: {}", line.trim()),
                None => status,
            },
        };
        let outcome = match output.status.code() {
            Some(124 | 137) => Outcome::Timeout { bound_s },
            Some(0) => match parse_reply(&String::from_utf8_lossy(&output.stdout), operation, n) {
                Err(detail) => Outcome::Invalid { detail },
                Ok(reply) => {
                    let outcome =
                        match anchor.and_then(|a| first_difference(a, &reply.coefficients)) {
                            Some(first_difference) => Outcome::Mismatch { first_difference },
                            None => Outcome::Match,
                        };
                    return Ok((outcome, Some(reply)));
                }
            },
            Some(code) => crash(format!("exit {code}")),
            // timeout(1) re-raises the arm's terminating signal on itself.
            None => crash(format!("signal {}", output.status.signal().unwrap_or(0))),
        };
        Ok((outcome, None))
    }
}

fn digest_file(path: &Path) -> Value {
    match Sha256Digest::of_file(path) {
        Ok(digest) => json!(digest.as_str()),
        Err(_) => json!("absent"),
    }
}

/// Digests of every file a command names and of the reference libraries it loads.
fn artifacts(command: &[String]) -> Value {
    let mut files = BTreeMap::new();
    for token in command.iter().filter(|t| t.contains('/')) {
        let path = Path::new(token);
        files.insert(token.clone(), digest_file(path));
        let Ok(ldd) = Command::new("ldd").arg(path).output() else {
            continue;
        };
        for line in String::from_utf8_lossy(&ldd.stdout).lines() {
            let mut fields = line.split_whitespace();
            let (Some(name), Some("=>"), Some(resolved)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if DIGESTED_LIBRARIES.iter().any(|lib| name.starts_with(lib)) {
                files.insert(resolved.to_owned(), digest_file(Path::new(resolved)));
            }
        }
    }
    json!(files)
}

fn gap_version(experiment: &Path) -> String {
    Command::new("bash")
        .arg(experiment.join("ext/gap-arm.sh"))
        .arg("version")
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|e| format!("unavailable: {e}"))
}

fn fixture_path(out: &Path, n: usize, seed: u64) -> Result<PathBuf> {
    let work = out.join("work");
    fs::create_dir_all(&work)?;
    let path = work.join(format!("input.{n}"));
    let mut file = io::BufWriter::new(fs::File::create(&path)?);
    write_fixture(&mut file, n, seed)?;
    file.flush()?;
    Ok(path)
}

fn status(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Match => "match".into(),
        Outcome::Mismatch { first_difference } => format!("mismatch at {first_difference}"),
        Outcome::Absent { path } => format!("absent {path}"),
        Outcome::Timeout { bound_s } => format!("timeout {bound_s}s"),
        Outcome::Crash { detail } => format!("crash ({detail})"),
        Outcome::Invalid { detail } => format!("invalid ({detail})"),
    }
}

/// A logged call: phase, order, arm and round.
type CallKey = (Phase, usize, String, usize);
/// Its outcome, time and gf2's coefficients or another arm's coefficient digest.
type CallRecord = (Outcome, Option<u64>, Option<String>);

struct Unit {
    options: Options,
    log: ExecutionLog,
    runners: Vec<Runner>,
    excluded: BTreeMap<String, String>,
    /// Logged calls by phase, order, arm and round.
    calls: BTreeMap<CallKey, CallRecord>,
}

impl Unit {
    fn record(&mut self, key: CallKey, outcome: Outcome, reply: Option<Reply>) -> Result<()> {
        let digest = reply
            .as_ref()
            .map(|r| Sha256Digest::of(r.coefficients.as_bytes()));
        let ns = reply
            .as_ref()
            .filter(|_| key.0 == Phase::Timed && !self.options.check)
            .map(|r| r.ns);
        let kept = reply.filter(|_| key.2 == GF2).map(|r| r.coefficients);
        let (phase, order, arm, round) = key.clone();
        self.log.append(&Event::Call {
            phase,
            order,
            arm,
            round,
            outcome: outcome.clone(),
            ns,
            coefficients_sha256: digest.clone(),
            coefficients: kept.clone(),
        })?;
        eprintln!(
            "{phase:?} n={order} round {round} {}: {}",
            key.2,
            status(&outcome)
        );
        let stored = kept.or_else(|| digest.map(|d| d.as_str().to_owned()));
        self.calls.insert(key, (outcome, ns, stored));
        Ok(())
    }

    /// Runs the call unless the log already holds it; returns the gf2 anchor's coefficients.
    fn ensure(
        &mut self,
        phase: Phase,
        n: usize,
        index: usize,
        round: usize,
        fixture: &Path,
        anchor: Option<&str>,
    ) -> Result<Option<String>> {
        let key = (phase, n, self.runners[index].name.clone(), round);
        if !self.calls.contains_key(&key) {
            let o = &self.options;
            let bound_s = if phase == Phase::Qualify {
                o.qualify_bound_s
            } else {
                o.bound_s
            };
            let (outcome, reply) =
                self.runners[index].call(o.operation, fixture, n, bound_s, anchor)?;
            self.record(key.clone(), outcome, reply)?;
        }
        let (outcome, _, stored) = &self.calls[&key];
        Ok((key.2 == GF2 && *outcome == Outcome::Match)
            .then(|| stored.clone())
            .flatten())
    }

    fn gf2_anchor(&mut self, phase: Phase, n: usize) -> Result<(PathBuf, String)> {
        let fixture = fixture_path(&self.options.out, n, self.options.seed)?;
        let anchor = self.ensure(phase, n, 0, 0, &fixture, None)?;
        let anchor =
            anchor.ok_or_else(|| format!("gf2 failed at order {n}; the unit has no anchor"))?;
        Ok((fixture, anchor))
    }

    /// Fails when no reference matched gf2 but two references agree with each other.
    fn consensus(&self, phase: Phase, n: usize) -> Result<()> {
        let rows: Vec<_> = self
            .calls
            .iter()
            .filter(|((p, o, a, _), _)| *p == phase && *o == n && a != GF2)
            .collect();
        if rows
            .iter()
            .any(|(_, (outcome, _, _))| *outcome == Outcome::Match)
        {
            return Ok(());
        }
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for ((_, _, arm, _), (outcome, _, stored)) in rows {
            if let (Outcome::Mismatch { .. }, Some(digest)) = (outcome, stored) {
                if let Some(other) = seen.insert(digest, arm) {
                    if other != arm {
                        return Err(format!(
                            "{other} and {arm} agree with each other and not with gf2 at order {n}"
                        )
                        .into());
                    }
                }
            }
        }
        Ok(())
    }

    fn run(mut self) -> Result<()> {
        let qualify = self.options.qualify.clone();
        for &q in &qualify {
            let (fixture, anchor) = self.gf2_anchor(Phase::Qualify, q)?;
            for index in 1..self.runners.len() {
                self.ensure(Phase::Qualify, q, index, 0, &fixture, Some(&anchor))?;
            }
            self.consensus(Phase::Qualify, q)?;
        }
        let qualified: Vec<usize> = (1..self.runners.len())
            .filter(|&i| {
                let runner = &self.runners[i];
                runner.eligible
                    && qualify.iter().all(|&q| {
                        self.calls[&(Phase::Qualify, q, runner.name.clone(), 0)].0 == Outcome::Match
                    })
            })
            .collect();

        let n = self.options.order;
        let (fixture, anchor) = self.gf2_anchor(Phase::Anchor, n)?;
        let mut timed: Vec<usize> = std::iter::once(0)
            .chain(qualified.iter().copied())
            .collect();
        for round in 1..=self.options.rounds {
            if round == 2 {
                let first: Vec<(&str, u64)> = qualified
                    .iter()
                    .filter_map(|&i| {
                        let name = self.runners[i].name.as_str();
                        match &self.calls[&(Phase::Timed, n, name.to_owned(), 1)] {
                            (Outcome::Match, Some(ns), _) => Some((name, *ns)),
                            _ => None,
                        }
                    })
                    .collect();
                let keep: BTreeSet<&str> = contenders(&first, self.options.repeat_within)
                    .into_iter()
                    .collect();
                timed.retain(|&i| i == 0 || keep.contains(self.runners[i].name.as_str()));
            }
            for index in rotation(&timed, round) {
                let gf2 = self.ensure(Phase::Timed, n, index, round, &fixture, Some(&anchor))?;
                if index == 0 && gf2.is_none() {
                    let key = (Phase::Timed, n, GF2.to_owned(), round);
                    return Err(format!(
                        "gf2 failed at order {n} in timed round {round}: {}",
                        status(&self.calls[&key].0)
                    )
                    .into());
                }
            }
        }
        self.consensus(Phase::Timed, n)?;
        self.summarize(&qualified)
    }

    fn summarize(&mut self, qualified: &[usize]) -> Result<()> {
        let o = &self.options;
        let (n, check) = (o.order, o.check);
        let mut medians = BTreeMap::new();
        let mut out = io::stdout().lock();
        writeln!(
            out,
            "{} n={n} seed={} bound={}s {}",
            o.operation,
            o.seed,
            o.bound_s,
            if check { "check (no timing)" } else { "timed" }
        )?;
        for (index, runner) in self.runners.iter().enumerate() {
            let qualification: Vec<String> = o
                .qualify
                .iter()
                .map(|&q| {
                    format!(
                        "{q}:{}",
                        status(&self.calls[&(Phase::Qualify, q, runner.name.clone(), 0)].0)
                    )
                })
                .collect();
            let rounds: Vec<&CallRecord> = (1..=o.rounds)
                .filter_map(|r| self.calls.get(&(Phase::Timed, n, runner.name.clone(), r)))
                .collect();
            let samples: Vec<u64> = rounds
                .iter()
                .filter(|(outcome, _, _)| *outcome == Outcome::Match)
                .filter_map(|(_, ns, _)| *ns)
                .collect();
            if !samples.is_empty() {
                medians.insert(runner.name.clone(), median(&samples));
            }
            let timed = if index == 0 || qualified.contains(&index) {
                rounds
                    .iter()
                    .map(|(outcome, _, _)| status(outcome))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else if let Some(recorded) = self.excluded.get(&runner.name) {
                format!("excluded: {recorded}")
            } else {
                "not timed: failed qualification".into()
            };
            let median = medians
                .get(&runner.name)
                .map_or("-".into(), |ns| ns.to_string());
            writeln!(
                out,
                "{}\t{}\t{}\tmedian_ns={median}",
                runner.name,
                qualification.join(" "),
                timed
            )?;
        }
        let denominator = self.runners[1..]
            .iter()
            .filter_map(|r| medians.get(&r.name).map(|&ns| (ns, r.name.clone())))
            .min_by_key(|&(ns, _)| ns);
        let ratio = denominator
            .as_ref()
            .zip(medians.get(GF2))
            .map(|((den, _), &gf2)| gf2 as f64 / *den as f64);
        if let (Some((den, name)), Some(ratio)) = (&denominator, ratio) {
            writeln!(
                out,
                "fastest reference {name} median_ns={den}; gf2 / reference = {ratio:.4}"
            )?;
        }
        self.log.append(&Event::Unit {
            medians_ns: medians,
            denominator: denominator.map(|(_, name)| name),
            ratio,
            complete: true,
        })?;
        Ok(())
    }
}

fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    let arms_text = fs::read_to_string(options.experiment.join("arms.tsv"))?;
    let arms: Vec<Arm> = parse_arms(&arms_text)?
        .into_iter()
        .filter(|arm| arm.operations.contains(&options.operation))
        .collect();
    let experiment = options.experiment.to_string_lossy().into_owned();
    let gf2_command = vec![
        std::env::current_exe()?.to_string_lossy().into_owned(),
        "arm".into(),
    ];
    let mut runners = vec![Runner {
        name: GF2.into(),
        command: gf2_command,
        eligible: true,
    }];
    let mut excluded = BTreeMap::new();
    let mut configured = BTreeMap::new();
    for arm in &arms {
        let command = arm.expanded(&options.stage, &experiment);
        configured.insert(
            arm.name.clone(),
            json!({ "command": command, "artifacts": artifacts(&command) }),
        );
        if let Admission::Excluded { recorded } = &arm.admission {
            excluded.insert(arm.name.clone(), recorded.clone());
        }
        runners.push(Runner {
            name: arm.name.clone(),
            command,
            eligible: arm.admission == Admission::Eligible,
        });
    }
    let configuration = json!({
        "operation": options.operation,
        "order": options.order,
        "seed": options.seed,
        "fixture": "row-major low bits of SplitMix64",
        "bound_s": options.bound_s,
        "qualify_bound_s": options.qualify_bound_s,
        "rounds": options.rounds,
        "repeat_within": options.repeat_within,
        "qualify": options.qualify,
        "check": options.check,
        "workers": 1,
        "arms_tsv_sha256": Sha256Digest::of(arms_text.as_bytes()).as_str(),
        // Compile and configure commands of the staged arms and the LTO NTL.
        "stage_build_options": fs::read_to_string(Path::new(&options.stage).join("build-options.txt"))
            .unwrap_or_else(|e| format!("unavailable: {e}")),
        "gap": gap_version(&options.experiment),
        "gap_sources": artifacts(&[
            options.experiment.join("ext/gap-arm.sh").to_string_lossy().into_owned(),
            options.experiment.join("ext/binpoly.g").to_string_lossy().into_owned(),
        ]),
        "arms": configured,
    });
    let root = RepositoryRoot::containing(&options.experiment)?;
    let record = RunRecord::observe(
        &root,
        Sha256Digest::of(serde_json::to_vec(&configuration)?.as_slice()),
        options.seed,
        RngIdentity {
            algorithm: RngAlgorithm::SplitMix64,
            version: "gf2_core::rng::splitmix64, low bit per entry".into(),
        },
    )?;
    let log_path = options.out.join("execution.jsonl");
    let mut log = ExecutionLog::open(&log_path)?;
    let mut calls = BTreeMap::new();
    for event in ExecutionLog::read::<Event>(&log_path)? {
        match event {
            Event::Run {
                mode,
                record: earlier,
                ..
            } => {
                let other = if earlier.identity != record.identity {
                    "another identity".to_owned()
                } else if mode != options.mode {
                    format!("mode {}", mode.as_str())
                } else {
                    continue;
                };
                return Err(format!(
                    "{} holds a run of {other}; use a new output directory",
                    log_path.display()
                )
                .into());
            }
            Event::Call {
                phase,
                order,
                arm,
                round,
                outcome,
                ns,
                coefficients_sha256,
                coefficients,
            } => {
                let stored = coefficients.or(coefficients_sha256.map(|d| d.as_str().to_owned()));
                calls.insert((phase, order, arm, round), (outcome, ns, stored));
            }
            _ => {}
        }
    }
    eprintln!(
        "host {} {} log {}",
        fs::read_to_string("/proc/sys/kernel/hostname")?.trim(),
        options.mode.as_str(),
        log_path.display()
    );
    log.append(&Event::Run {
        mode: options.mode,
        record: Box::new(record),
        configuration,
    })?;
    Unit {
        options,
        log,
        runners,
        excluded,
        calls,
    }
    .run()
}

fn arm(operation: &str, fixture: &str) -> Result<()> {
    let operation: Operation = operation.parse()?;
    let a = read_fixture(&fs::read(fixture)?)?;
    let start = Instant::now();
    let p = operation.apply(&a);
    let ns = start.elapsed().as_nanos();
    let bits = coefficients(&p);
    println!("{ns} {} {bits}", bits.len());
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("fixture") if (2..=3).contains(&args.len()) => {
            let seed = args.get(2).map_or(Ok(12345), |s| s.parse())?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            write_fixture(&mut out, args[1].parse()?, seed)?;
            Ok(out.flush()?)
        }
        Some("arm") if args.len() == 3 => arm(&args[1], &args[2]),
        Some("run") => run(&args[1..]),
        _ => Err("usage: binpoly-compare fixture <n> [<seed>] | arm <operation> <fixture> | run <options>".into()),
    }
}

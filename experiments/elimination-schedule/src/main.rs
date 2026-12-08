//! GF(2) elimination table-schedule sweep for @/issue/6b6e0658: square RREF with
//! left-to-right and right-to-left pivots and inversion.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::hint::black_box;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use std::{env, fs};

use experiments_common::{
    publish_atomic, ExecutionLog, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord,
    Sha256Digest,
};
use gf2_core::alg::gauss::{invert, invert_route, invert_with_schedule, InvertRoute};
use gf2_core::alg::rref::{rref, rref_with_schedule, TableSchedule};
use gf2_core::matrix::BitMatrix;
use gf2_core::rng::splitmix64;
use gf2_core::tuning::host_caches;
use serde::{Deserialize, Serialize};

/// Multiples of 64, so random rows have no padding bits.
const ORDERS: [usize; 7] = [64, 128, 256, 512, 1024, 2048, 4096];
const SHAPES: [Shape; 3] = [Shape::Rref, Shape::RrefRight, Shape::Invert];
const ROUNDS: usize = 6;
const TARGET: Duration = Duration::from_millis(200);
const SEED: u64 = 0x6b6e_0658;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    Rref,
    Invert,
    /// `rref` with right-to-left pivots; last, so the other inputs keep their seeds.
    RrefRight,
}

/// Part A, every round of which runs first, holds the default and the smallest
/// budget per first-stripe table count; part B holds the other distinct schedules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    A,
    B,
}

/// One round of one part's arms for one shape and order: the resume granule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Unit {
    part: Part,
    shape: Shape,
    order: usize,
    round: usize,
}

/// An explicit schedule; `None` in its place is the default `rref` or `invert`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Schedule {
    bits: usize,
    /// Tables in the first stripe; later stripes, with shorter rows, may get more.
    tables: usize,
    budget: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct Configuration {
    orders: Vec<usize>,
    rounds: usize,
    target_ns: u64,
    l1d: usize,
    l2: usize,
    l3_share: usize,
    cpus_allowed: String,
    window: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Timing {
    schedule: Option<Schedule>,
    calls: u64,
    ns_per_call: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Start {
        run: Box<RunRecord>,
        configuration: Configuration,
    },
    Round {
        #[serde(flatten)]
        unit: Unit,
        timings: Vec<Timing>,
    },
    /// The run stopped before `next` for its time budget.
    Stop {
        elapsed_s: f64,
        budget_minutes: u64,
        next: Unit,
    },
}

/// Row words of the eliminated matrix: the augmented one for inversion.
fn stride(shape: Shape, order: usize) -> usize {
    match shape {
        Shape::Rref | Shape::RrefRight => order.div_ceil(64),
        Shape::Invert => (2 * order).div_ceil(64),
    }
}

/// Tables per stripe for every row suffix in words the elimination presents,
/// longest first. A first stripe of one table selects the single-table path,
/// which keeps one table in every stripe.
fn tables_map(shape: Shape, order: usize, schedule: Schedule) -> Vec<usize> {
    let schedule = TableSchedule::new(schedule.bits, schedule.budget);
    let stride = stride(shape, order);
    let words = order.div_ceil(64);
    if schedule.tables(stride) == 1 {
        return vec![1; words];
    }
    (0..words).map(|w| schedule.tables(stride - w)).collect()
}

/// The smallest budget of every distinct ascending-elimination schedule at
/// `bits`, among budgets up to `l3_share` and budget 0. Maps are monotone in
/// the budget, so they change only at the budgets `k · 8 · suffix · 2^bits`.
fn ascending_schedules(shape: Shape, order: usize, bits: usize, l3_share: usize) -> Vec<Schedule> {
    let stride = stride(shape, order);
    let budgets: BTreeSet<usize> = (0..order.div_ceil(64))
        .flat_map(|w| {
            let table = ((stride - w) * 8) << bits;
            (2..).map(move |k| k * table).take_while(move |&budget| {
                TableSchedule::new(bits, budget).tables(stride - w) == budget / table
            })
        })
        .filter(|&budget| budget <= l3_share)
        .chain([0])
        .collect();
    let mut schedules: Vec<Schedule> = Vec::new();
    let mut last = None;
    for budget in budgets {
        let schedule = Schedule {
            bits,
            tables: TableSchedule::new(bits, budget).tables(stride),
            budget,
        };
        let map = tables_map(shape, order, schedule);
        if last.as_ref() != Some(&map) {
            schedules.push(schedule);
            last = Some(map);
        }
    }
    schedules
}

/// Part A is the default and every width, with one full-width table for right
/// pivots and otherwise the smallest budget per first-stripe table count. Part
/// B is every other distinct ascending schedule; right pivots have none.
fn arms(part: Part, shape: Shape, order: usize, l3_share: usize) -> Vec<Option<Schedule>> {
    let row_bytes = stride(shape, order) * 8;
    let mut arms = if part == Part::A { vec![None] } else { vec![] };
    for bits in 1..=10 {
        if shape == Shape::RrefRight {
            if part == Part::A {
                arms.push(Some(Schedule {
                    bits,
                    tables: 1,
                    budget: row_bytes << bits,
                }));
            }
            continue;
        }
        arms.extend(
            ascending_schedules(shape, order, bits, l3_share)
                .into_iter()
                .filter(|s| {
                    let first = s.budget == 0 || s.budget == s.tables * (row_bytes << bits);
                    first == (part == Part::A)
                })
                .map(Some),
        );
    }
    arms
}

/// Every unit in run order: all of part A, then part B.
fn plan(rounds: usize, l3_share: usize) -> Vec<(Unit, Vec<Option<Schedule>>)> {
    let mut units = Vec::new();
    for part in [Part::A, Part::B] {
        for order in ORDERS {
            for shape in SHAPES {
                let arms = arms(part, shape, order, l3_share);
                if arms.is_empty() {
                    continue;
                }
                for round in 1..=rounds {
                    let unit = Unit {
                        part,
                        shape,
                        order,
                        round,
                    };
                    units.push((unit, arms.clone()));
                }
            }
        }
    }
    units
}

/// The calling CPU's share of its L3 per physical core.
fn l3_share(cpu: &str) -> io::Result<usize> {
    let read = |path: &str| fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/{path}"));
    let count = |list: String| -> usize {
        list.trim()
            .split(',')
            .map(|range| match range.split_once('-') {
                Some((a, b)) => {
                    b.parse::<usize>().unwrap_or(0) + 1 - a.parse::<usize>().unwrap_or(0)
                }
                None => 1,
            })
            .sum()
    };
    let size = read("cache/index3/size")?;
    let kib = (read("cache/index3/level")?.trim() == "3")
        .then(|| size.trim().strip_suffix('K')?.parse::<usize>().ok())
        .flatten()
        .ok_or_else(|| io::Error::other("cache index3 is not an L3 size in KiB"))?;
    let threads_per_core = count(read("topology/thread_siblings_list")?);
    Ok((kib << 10) * threads_per_core / count(read("cache/index3/shared_cpu_list")?))
}

/// The first seeded matrix of the cell, full-rank for inversion.
fn input(shape: Shape, order: usize) -> BitMatrix {
    (0..)
        .map(|attempt: u64| {
            let mut state = SEED ^ ((order as u64) << 16) ^ ((shape as u64) << 8) ^ attempt;
            let mut matrix = BitMatrix::zeros(order, order);
            for row in 0..order {
                matrix
                    .row_words_mut(row)
                    .fill_with(|| splitmix64(&mut state));
            }
            matrix
        })
        .find(|matrix| shape != Shape::Invert || rref(matrix, false).rank == order)
        .expect("a random square matrix is invertible with probability above 1/4")
}

fn call(shape: Shape, matrix: &BitMatrix, schedule: Option<Schedule>) {
    let matrix = black_box(matrix);
    let table = |s: Schedule| TableSchedule::new(s.bits, s.budget);
    match (shape, schedule) {
        (Shape::Rref, None) => drop(black_box(rref(matrix, false))),
        (Shape::Rref, Some(s)) => drop(black_box(rref_with_schedule(matrix, false, table(s)))),
        (Shape::RrefRight, None) => drop(black_box(rref(matrix, true))),
        (Shape::RrefRight, Some(s)) => drop(black_box(rref_with_schedule(matrix, true, table(s)))),
        (Shape::Invert, None) => drop(black_box(invert(matrix))),
        (Shape::Invert, Some(s)) => drop(black_box(invert_with_schedule(matrix, table(s)))),
    }
}

/// Calls until `target` has elapsed, at least once.
fn time(shape: Shape, matrix: &BitMatrix, schedule: Option<Schedule>, target: Duration) -> Timing {
    let start = Instant::now();
    let mut calls = 0;
    while calls == 0 || start.elapsed() < target {
        call(shape, matrix, schedule);
        calls += 1;
    }
    let ns_per_call = start.elapsed().as_nanos() as f64 / calls as f64;
    Timing {
        schedule,
        calls,
        ns_per_call,
    }
}

/// Seconds a full-run round of `arms` takes: each arm runs for `TARGET` or one
/// call, whichever is longer, bounded by the slowest call logged for the cell,
/// plus the warm-up call.
fn estimate(unit: Unit, arms: usize, events: &[Event]) -> f64 {
    let slowest = events
        .iter()
        .filter_map(|event| match event {
            Event::Round { unit: u, timings } if (u.shape, u.order) == (unit.shape, unit.order) => {
                Some(timings)
            }
            _ => None,
        })
        .flatten()
        .map(|timing| timing.ns_per_call / 1e9)
        .fold(0.0, f64::max);
    arms as f64 * slowest.max(TARGET.as_secs_f64()) + slowest
}

fn cpus_allowed() -> io::Result<String> {
    let status = fs::read_to_string("/proc/self/status")?;
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .map(str::trim)
        .ok_or_else(|| io::Error::other("no Cpus_allowed_list in /proc/self/status"))?;
    if allowed.contains([',', '-']) {
        return Err(io::Error::other(format!(
            "pin the sweep to one CPU; allowed CPUs are {allowed}"
        )));
    }
    Ok(allowed.to_owned())
}

struct Args {
    output: PathBuf,
    dry_run: bool,
    budget_minutes: Option<u64>,
}

fn parse_args() -> io::Result<Args> {
    let usage = || {
        io::Error::other(
            "usage: elimination-schedule --output DIR [--dry-run] [--budget-minutes N]",
        )
    };
    let (mut output, mut dry_run, mut budget_minutes) = (None, false, None);
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--output") => output = Some(PathBuf::from(args.next().ok_or_else(usage)?)),
            Some("--dry-run") => dry_run = true,
            Some("--budget-minutes") => {
                let value = args.next().ok_or_else(usage)?;
                budget_minutes = Some(
                    value
                        .to_str()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(usage)?,
                );
            }
            _ => return Err(usage()),
        }
    }
    Ok(Args {
        output: output.ok_or_else(usage)?,
        dry_run,
        budget_minutes,
    })
}

fn default_schedule(shape: Shape, order: usize) -> String {
    let schedule = match shape {
        Shape::Rref => TableSchedule::for_shape(order, order),
        Shape::RrefRight => TableSchedule::for_right_pivot(order, order),
        Shape::Invert if invert_route(order) == InvertRoute::Scalar => return "scalar".into(),
        Shape::Invert => TableSchedule::for_shape(order, 2 * order),
    };
    format!("b{} budget {}", schedule.table_bits, schedule.table_bytes)
}

fn label(schedule: Option<Schedule>) -> String {
    schedule.map_or("default".into(), |s| {
        format!("b{} T{} budget {}", s.bits, s.tables, s.budget)
    })
}

fn summary(
    record: &RunRecord,
    configuration: &Configuration,
    events: &[Event],
    plan: &[(Unit, Vec<Option<Schedule>>)],
) -> String {
    let mut samples: BTreeMap<_, Vec<f64>> = BTreeMap::new();
    let mut done: BTreeMap<Part, usize> = BTreeMap::new();
    for event in events {
        if let Event::Round { unit, timings } = event {
            *done.entry(unit.part).or_default() += 1;
            for timing in timings {
                let key = (unit.shape, unit.order, unit.part, timing.schedule);
                samples
                    .entry(key)
                    .or_default()
                    .push(timing.ns_per_call / 1e3);
            }
        }
    }
    // (median, min, max) in microseconds per call.
    let stats: BTreeMap<_, _> = samples
        .into_iter()
        .map(|(key, mut values)| {
            values.sort_by(f64::total_cmp);
            let n = values.len();
            let median = (values[(n - 1) / 2] + values[n / 2]) / 2.0;
            (key, (median, values[0], values[n - 1]))
        })
        .collect();
    let identity = &record.identity;
    let mut out = format!(
        "# GF(2) elimination schedule sweep\n\n\
         Harness `experiments/elimination-schedule`, executable SHA-256 `{}`, source {}.\n\
         Host {} with L1d {} B, L2 {} B and L3 share {} B, CPU {}, {}.\n\
         {} rounds of at least {} ms per arm, in alternating arm order; seed {:#x}.\n\
         Cells give the median and [min, max] over rounds in µs per call.\n",
        identity.executable_sha256,
        record.source_revision,
        identity.host.cpu.model,
        configuration.l1d,
        configuration.l2,
        configuration.l3_share,
        configuration.cpus_allowed,
        if configuration.window {
            "benchmark window"
        } else {
            "indication"
        },
        configuration.rounds,
        configuration.target_ns / 1_000_000,
        identity.seed,
    );
    for part in [Part::A, Part::B] {
        let total = plan.iter().filter(|(unit, _)| unit.part == part).count();
        let done = done.get(&part).copied().unwrap_or(0);
        out += &format!("Part {part:?}: {done} of {total} units done.\n");
    }
    for shape in SHAPES {
        out += &format!(
            "\n## {shape:?}\n\n| Order | Default schedule | Default | Best | Best arm | Default/best |\n|---:|---|---:|---:|---|---:|\n"
        );
        for order in ORDERS {
            let Some(default) = stats.get(&(shape, order, Part::A, None)) else {
                continue;
            };
            let (best_key, best) = stats
                .iter()
                .filter(|(key, _)| key.0 == shape && key.1 == order)
                .min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
                .expect("the default arm is present");
            out += &format!(
                "| {order} | {} | {:.1} | {:.1} | {} | {:.2} |\n",
                default_schedule(shape, order),
                default.0,
                best.0,
                label(best_key.3),
                default.0 / best.0
            );
        }
        out += "\nPart A, by first-stripe table count T:\n\n| Order | T |";
        out += &(1..=10)
            .map(|bits| format!(" b{bits} |"))
            .collect::<String>();
        out += "\n|---:|---:|";
        out += &"---:|".repeat(10);
        out.push('\n');
        let counts: BTreeSet<usize> = stats
            .keys()
            .filter_map(|key| key.3.map(|s| s.tables))
            .collect();
        for order in ORDERS {
            for &tables in &counts {
                let cells: Vec<_> = (1..=10)
                    .map(|bits| {
                        stats
                            .iter()
                            .find(|(key, _)| {
                                (key.0, key.1, key.2) == (shape, order, Part::A)
                                    && key.3.is_some_and(|s| (s.bits, s.tables) == (bits, tables))
                            })
                            .map_or(" |".into(), |(_, (median, min, max))| {
                                format!(" {median:.1} [{min:.1}, {max:.1}] |")
                            })
                    })
                    .collect();
                if cells.iter().any(|cell| cell != " |") {
                    out += &format!("| {order} | {tables} |{}\n", cells.concat());
                }
            }
        }
        if shape == Shape::RrefRight {
            continue;
        }
        out += "\nPart B, the best arm per width as median, first-stripe count and budget, \
                over the arms timed:\n\n| Order | Arms |";
        out += &(1..=10)
            .map(|bits| format!(" b{bits} |"))
            .collect::<String>();
        out += "\n|---:|---:|";
        out += &"---|".repeat(10);
        out.push('\n');
        for order in ORDERS {
            let cell = stats
                .iter()
                .filter(|(key, _)| (key.0, key.1, key.2) == (shape, order, Part::B));
            let arms = cell.clone().count();
            if arms == 0 {
                continue;
            }
            let cells: String = (1..=10)
                .map(|bits| {
                    cell.clone()
                        .filter(|(key, _)| key.3.is_some_and(|s| s.bits == bits))
                        .min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
                        .map_or(" |".into(), |(key, (median, ..))| {
                            let s = key.3.expect("part B arms are explicit");
                            format!(" {median:.1} T{} {} |", s.tables, s.budget)
                        })
                })
                .collect();
            out += &format!("| {order} | {arms} |{cells}\n");
        }
    }
    out
}

/// Prints arm counts and full-run estimates per part, shape and order, from
/// the one call per arm a dry run times.
fn report_dry_run(events: &[Event], plan: &[(Unit, Vec<Option<Schedule>>)]) {
    let target = TARGET.as_secs_f64();
    let mut seconds: BTreeMap<(Part, Shape, usize), f64> = BTreeMap::new();
    for event in events {
        if let Event::Round { unit, timings } = event {
            let round: f64 = timings
                .iter()
                .map(|timing| (timing.ns_per_call / 1e9).max(target))
                .sum();
            *seconds
                .entry((unit.part, unit.shape, unit.order))
                .or_default() += round;
        }
    }
    println!("part shape order arms round_min full_min");
    let mut totals: BTreeMap<Part, (usize, f64, f64)> = BTreeMap::new();
    for (unit, arms) in plan.iter().filter(|(unit, _)| unit.round == 1) {
        let round = seconds.get(&(unit.part, unit.shape, unit.order)).copied();
        let total = totals.entry(unit.part).or_default();
        total.0 += arms.len();
        if let Some(round) = round {
            total.1 = total.1.max(round);
            total.2 += ROUNDS as f64 * round;
        }
        println!(
            "{:?} {:?} {} {} {} {}",
            unit.part,
            unit.shape,
            unit.order,
            arms.len(),
            round.map_or("-".into(), |r| format!("{:.1}", r / 60.0)),
            round.map_or("-".into(), |r| format!("{:.1}", ROUNDS as f64 * r / 60.0)),
        );
    }
    for (part, (arms, largest, full)) in totals {
        println!(
            "part {part:?}: {arms} arms; largest unit {:.1} min; estimated full run over timed cells {:.1} min",
            largest / 60.0,
            full / 60.0
        );
    }
}

fn run() -> io::Result<()> {
    let Args {
        output,
        dry_run,
        budget_minutes,
    } = parse_args()?;
    let started = Instant::now();
    let caches = host_caches();
    let cpus = cpus_allowed()?;
    // A dry run times one call per arm, from which a full run is estimated.
    let (rounds, target) = if dry_run {
        (1, Duration::ZERO)
    } else {
        (ROUNDS, TARGET)
    };
    let configuration = Configuration {
        orders: ORDERS.to_vec(),
        rounds,
        target_ns: target.as_nanos() as u64,
        l1d: caches.l1d,
        l2: caches.l2,
        l3_share: l3_share(&cpus)?,
        cpus_allowed: cpus,
        window: env::var_os("GF2_BENCH_WINDOW").is_some_and(|value| value == "1"),
    };
    let record = RunRecord::observe(
        &RepositoryRoot::containing(&env::current_dir()?)?,
        Sha256Digest::of(&serde_json::to_vec(&configuration)?),
        SEED,
        RngIdentity {
            algorithm: RngAlgorithm::SplitMix64,
            version: "gf2_core::rng::splitmix64".into(),
        },
    )?;
    let path = output.join("execution.jsonl");
    let mut log = ExecutionLog::open(&path)?;
    let mut events: Vec<Event> = ExecutionLog::read(&path)?;
    match events.first() {
        None => log.append(&Event::Start {
            run: Box::new(record.clone()),
            configuration: configuration.clone(),
        })?,
        Some(Event::Start { run, .. }) if run.identity == record.identity => {}
        Some(_) => return Err(io::Error::other(
            "the execution log belongs to another run identity; choose another output directory",
        )),
    }
    let done: BTreeSet<Unit> = events
        .iter()
        .filter_map(|event| match event {
            Event::Round { unit, .. } => Some(*unit),
            _ => None,
        })
        .collect();
    let plan = plan(rounds, configuration.l3_share);
    // A dry run's clock says nothing about a full run, so it counts the
    // estimates of the units it has timed instead.
    let mut estimated = 0.0;
    let mut matrix: Option<((Shape, usize), BitMatrix)> = None;
    let pending = plan.iter().filter(|(unit, _)| !done.contains(unit));
    for (started_units, (unit, arms)) in pending.enumerate() {
        let estimate = estimate(*unit, arms.len(), &events);
        if let Some(budget) = budget_minutes {
            let elapsed = if dry_run {
                estimated
            } else {
                started.elapsed().as_secs_f64()
            };
            if started_units > 0 && elapsed + estimate > budget as f64 * 60.0 {
                log.append(&Event::Stop {
                    elapsed_s: elapsed,
                    budget_minutes: budget,
                    next: *unit,
                })?;
                break;
            }
        }
        estimated += estimate;
        let cell = (unit.shape, unit.order);
        if matrix.as_ref().is_none_or(|(key, _)| *key != cell) {
            matrix = Some((cell, input(unit.shape, unit.order)));
        }
        let (_, matrix) = matrix.as_ref().expect("the cell's matrix is built");
        let mut arms = arms.clone();
        if unit.round % 2 == 0 {
            arms.reverse();
        }
        call(unit.shape, matrix, arms[0]);
        let timings = arms
            .into_iter()
            .map(|schedule| time(unit.shape, matrix, schedule, target))
            .collect();
        let event = Event::Round {
            unit: *unit,
            timings,
        };
        log.append(&event)?;
        events.push(event);
    }
    publish_atomic(
        &output.join("summary.md"),
        summary(&record, &configuration, &events, &plan).as_bytes(),
    )?;
    if dry_run {
        report_dry_run(&events, &plan);
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("elimination-schedule: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L3_SHARES: [usize; 3] = [1 << 20, 4 << 20, usize::MAX];

    /// The enumeration of ef2769609, verbatim.
    fn ef2769609_arms(shape: Shape, order: usize, l3_share: usize) -> Vec<Option<Schedule>> {
        let row_bytes = match shape {
            Shape::Rref | Shape::RrefRight => order / 8,
            Shape::Invert => order / 4,
        };
        let mut arms = vec![None];
        for bits in 1..=10 {
            let table = row_bytes << bits;
            if shape == Shape::RrefRight {
                arms.push(Some(Schedule {
                    bits,
                    tables: 1,
                    budget: table,
                }));
                continue;
            }
            let fused = (1..)
                .take_while(|&tables| {
                    TableSchedule::new(bits, tables * table).tables(row_bytes / 8) == tables
                })
                .last()
                .unwrap_or(1);
            let most = fused
                .min(order.div_ceil(bits))
                .min((l3_share / table).max(1));
            arms.extend((1..=most).map(|tables| {
                let budget = if tables == 1 { 0 } else { tables * table };
                Some(Schedule {
                    bits,
                    tables,
                    budget,
                })
            }));
        }
        arms
    }

    #[test]
    fn part_a_is_the_ef2769609_enumeration() {
        for l3_share in L3_SHARES {
            for shape in SHAPES {
                for order in ORDERS {
                    assert_eq!(
                        arms(Part::A, shape, order, l3_share),
                        ef2769609_arms(shape, order, l3_share),
                        "{shape:?} {order} {l3_share}"
                    );
                }
            }
        }
    }

    #[test]
    fn budgets_diverging_after_the_first_stripe_are_distinct_arms() {
        let all = ascending_schedules(Shape::Rref, 128, 4, usize::MAX);
        for budget in [512, 640] {
            assert!(
                all.contains(&Schedule {
                    bits: 4,
                    tables: 2,
                    budget
                }),
                "budget {budget}"
            );
        }
        assert!(
            arms(Part::B, Shape::Rref, 128, usize::MAX).contains(&Some(Schedule {
                bits: 4,
                tables: 2,
                budget: 640
            }))
        );
    }

    #[test]
    fn every_arm_has_a_distinct_map() {
        for shape in [Shape::Rref, Shape::Invert] {
            for order in ORDERS {
                let mut maps = BTreeSet::new();
                for part in [Part::A, Part::B] {
                    for schedule in arms(part, shape, order, usize::MAX).into_iter().flatten() {
                        assert!(
                            maps.insert((schedule.bits, tables_map(shape, order, schedule))),
                            "{shape:?} {order} {schedule:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_budget_maps_to_an_arm_at_most_its_size() {
        for shape in [Shape::Rref, Shape::Invert] {
            for order in [64, 128, 256] {
                for bits in 1..=10 {
                    let schedules = ascending_schedules(shape, order, bits, usize::MAX);
                    let step = (8 << bits) / 4;
                    for budget in (0..=9 * stride(shape, order) * (8 << bits)).step_by(step) {
                        let map = tables_map(
                            shape,
                            order,
                            Schedule {
                                bits,
                                tables: 0,
                                budget,
                            },
                        );
                        let arm = schedules
                            .iter()
                            .rev()
                            .find(|s| s.budget <= budget)
                            .expect("budget 0 is an arm");
                        assert_eq!(
                            tables_map(shape, order, *arm),
                            map,
                            "{shape:?} {order} b{bits} {budget}"
                        );
                    }
                }
            }
        }
    }
}

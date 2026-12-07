//! GF(2) elimination table-schedule sweep for @/issue/6b6e0658: square RREF with
//! left-to-right and right-to-left pivots and inversion at every table width and
//! every distinct count of tables per stripe.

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

/// An explicit schedule; `None` in its place is the default `rref` or `invert`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Schedule {
    bits: usize,
    /// Tables in the first stripe; later stripes, with shorter rows, get more.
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
        shape: Shape,
        order: usize,
        round: usize,
        timings: Vec<Timing>,
    },
}

/// The default, then per width the smallest budget giving each table count
/// that is a power of two or the largest fitting L1d, L2 or `l3_share`, up to
/// the `l3_share` one. One table takes the single-table path whatever the
/// budget, and stripes stop growing at the matrix's order.
fn arms(shape: Shape, order: usize, caches: [usize; 3]) -> Vec<Option<Schedule>> {
    let row_bytes = match shape {
        Shape::Rref | Shape::RrefRight => order / 8,
        Shape::Invert => order / 4,
    };
    let mut arms = vec![None];
    for bits in 1..=10 {
        let table = row_bytes << bits;
        let fused = (1..)
            .take_while(|&tables| {
                TableSchedule::new(bits, tables * table).tables(row_bytes / 8) == tables
            })
            .last()
            .unwrap_or(1);
        let most = fused
            .min(order.div_ceil(bits))
            .min((caches[2] / table).max(1));
        let edges = caches.map(|cache| (cache / table).clamp(1, most));
        let admitted = |tables: &usize| tables.is_power_of_two() || edges.contains(tables);
        arms.extend((1..=most).filter(admitted).map(|tables| {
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

fn parse_args() -> io::Result<(PathBuf, bool)> {
    let usage = || io::Error::other("usage: elimination-schedule --output DIR [--dry-run]");
    let (mut output, mut dry_run) = (None, false);
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--output") => output = Some(PathBuf::from(args.next().ok_or_else(usage)?)),
            Some("--dry-run") => dry_run = true,
            _ => return Err(usage()),
        }
    }
    Ok((output.ok_or_else(usage)?, dry_run))
}

fn default_schedule(shape: Shape, order: usize) -> String {
    let cols = match shape {
        Shape::Rref | Shape::RrefRight => order,
        Shape::Invert if invert_route(order) == InvertRoute::Scalar => return "scalar".into(),
        Shape::Invert => 2 * order,
    };
    let schedule = TableSchedule::for_shape(order, cols);
    format!("b{} budget {}", schedule.table_bits, schedule.table_bytes)
}

fn label(schedule: Option<Schedule>) -> String {
    schedule.map_or("default".into(), |s| {
        format!("b{} T{} budget {}", s.bits, s.tables, s.budget)
    })
}

fn summary(record: &RunRecord, configuration: &Configuration, rounds: &[Event]) -> String {
    let mut samples: BTreeMap<_, Vec<f64>> = BTreeMap::new();
    for event in rounds {
        if let Event::Round {
            shape,
            order,
            timings,
            ..
        } = event
        {
            for timing in timings {
                let key = (*shape, *order, timing.schedule);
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
    for shape in [Shape::Rref, Shape::RrefRight, Shape::Invert] {
        out += &format!(
            "\n## {shape:?}\n\n| Order | Default schedule | Default | Best | Best arm | Default/best |\n|---:|---|---:|---:|---|---:|\n"
        );
        for order in ORDERS {
            let Some(default) = stats.get(&(shape, order, None)) else {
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
                label(best_key.2),
                default.0 / best.0
            );
        }
        out += "\n| Order | T |";
        out += &(1..=10)
            .map(|bits| format!(" b{bits} |"))
            .collect::<String>();
        out += "\n|---:|---:|";
        out += &"---:|".repeat(10);
        out.push('\n');
        let counts: BTreeSet<usize> = stats
            .keys()
            .filter_map(|key| key.2.map(|s| s.tables))
            .collect();
        for order in ORDERS {
            for &tables in &counts {
                let cells: Vec<_> = (1..=10)
                    .map(|bits| {
                        stats
                            .iter()
                            .find(|(key, _)| {
                                (key.0, key.1) == (shape, order)
                                    && key.2.is_some_and(|s| (s.bits, s.tables) == (bits, tables))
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
    }
    out
}

fn run() -> io::Result<()> {
    let (output, dry_run) = parse_args()?;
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
    let mut done: BTreeSet<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Round {
                shape,
                order,
                round,
                ..
            } => Some((*shape, *order, *round)),
            Event::Start { .. } => None,
        })
        .collect();
    for order in ORDERS {
        for shape in [Shape::Rref, Shape::RrefRight, Shape::Invert] {
            if (1..=rounds).all(|round| done.contains(&(shape, order, round))) {
                continue;
            }
            let matrix = input(shape, order);
            for round in 1..=rounds {
                if done.contains(&(shape, order, round)) {
                    continue;
                }
                let mut arms = arms(
                    shape,
                    order,
                    [caches.l1d, caches.l2, configuration.l3_share],
                );
                if round % 2 == 0 {
                    arms.reverse();
                }
                call(shape, &matrix, arms[0]);
                let timings = arms
                    .into_iter()
                    .map(|schedule| time(shape, &matrix, schedule, target))
                    .collect();
                let event = Event::Round {
                    shape,
                    order,
                    round,
                    timings,
                };
                log.append(&event)?;
                events.push(event);
                done.insert((shape, order, round));
            }
        }
    }
    publish_atomic(
        &output.join("summary.md"),
        summary(&record, &configuration, &events).as_bytes(),
    )?;
    if dry_run {
        let full_ns: f64 = events
            .iter()
            .filter_map(|event| match event {
                Event::Round { timings, .. } => Some(timings),
                Event::Start { .. } => None,
            })
            .flatten()
            .map(|timing| ROUNDS as f64 * timing.ns_per_call.max(TARGET.as_nanos() as f64))
            .sum();
        let arms: usize = events
            .iter()
            .filter_map(|event| match event {
                Event::Round { timings, .. } => Some(timings.len()),
                Event::Start { .. } => None,
            })
            .sum();
        println!("{arms} arms; estimated full run: {:.1} min", full_ns / 60e9);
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

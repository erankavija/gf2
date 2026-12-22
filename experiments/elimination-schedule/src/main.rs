//! GF(2) elimination table schedules for RREF and inversion (@/issue/6b6e0658),
//! and PLE and ordered column elimination (@/issue/bdb6ade1).

#![deny(unsafe_code)]

mod placement;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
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
use gf2_core::alg::gauss::{invert_route, InvertRoute};
use gf2_core::alg::rref::{
    ordered_column_elimination, ordered_column_elimination_with_schedule, TableSchedule,
};
use gf2_core::rng::splitmix64;
use gf2_core::tuning::host_caches;
use gf2_core::{BitMatrix, PivotOrder};
use placement::{Placement, PlacingAllocator};
use serde::{Deserialize, Serialize};

#[global_allocator]
static ALLOCATOR: PlacingAllocator = PlacingAllocator;

/// Multiples of 64, so random rows have no padding bits.
const ORDERS: [usize; 7] = [64, 128, 256, 512, 1024, 2048, 4096];
const RECTANGLES: [Size; 4] = [
    Size {
        rows: 256,
        cols: 1024,
    },
    Size {
        rows: 256,
        cols: 1792,
    },
    Size {
        rows: 1024,
        cols: 4096,
    },
    Size {
        rows: 1024,
        cols: 8192,
    },
];
/// The ordered-elimination cells whose best width @/issue/bdb6ade1 rechecks
/// in matched layouts.
const LAYOUT_SIZES: [Size; 4] = [
    Size {
        rows: 1024,
        cols: 1024,
    },
    Size {
        rows: 1024,
        cols: 4096,
    },
    Size {
        rows: 2048,
        cols: 2048,
    },
    Size {
        rows: 4096,
        cols: 4096,
    },
];
const ROUNDS: usize = 6;
const TARGET: Duration = Duration::from_millis(200);
const SEED: u64 = 0x6b6e_0658;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Original,
    Ple,
    Ordered,
    PleFused,
    OrderedLayout,
}

impl Mode {
    fn shapes(self) -> &'static [Shape] {
        match self {
            Self::Original => &[Shape::Rref, Shape::RrefRight, Shape::Invert],
            Self::Ple => &[Shape::Ple],
            Self::Ordered => &[Shape::Ordered],
            Self::PleFused => &[Shape::PleFused],
            Self::OrderedLayout => &[Shape::OrderedLayout],
        }
    }

    fn sizes(self, order: Option<usize>) -> Vec<Size> {
        if let Some(order) = order {
            return vec![Size::square(order)];
        }
        if self == Self::OrderedLayout {
            return LAYOUT_SIZES.to_vec();
        }
        let mut sizes: Vec<_> = ORDERS.into_iter().map(Size::square).collect();
        if self != Self::Original {
            sizes.extend(RECTANGLES);
        }
        sizes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Size {
    rows: usize,
    cols: usize,
}

impl Size {
    fn square(order: usize) -> Self {
        Self {
            rows: order,
            cols: order,
        }
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}×{}", self.rows, self.cols)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    Rref,
    Invert,
    /// `rref` with right-to-left pivots.
    RrefRight,
    Ple,
    Ordered,
    /// PLE over the distinct fused-table schedules.
    PleFused,
    /// Ordered elimination at the contested widths in two placements.
    OrderedLayout,
}

impl Shape {
    fn is_single_table(self) -> bool {
        matches!(
            self,
            Self::RrefRight | Self::Ple | Self::Ordered | Self::OrderedLayout
        )
    }

    fn widths(self) -> std::ops::RangeInclusive<usize> {
        if self == Self::OrderedLayout {
            7..=9
        } else {
            1..=10
        }
    }

    /// Maximum table row length in words.
    fn stride(self, size: Size) -> usize {
        match self {
            Self::Rref | Self::RrefRight | Self::Ple | Self::PleFused => size.cols.div_ceil(64),
            Self::Invert => (2 * size.cols).div_ceil(64),
            Self::Ordered | Self::OrderedLayout => size.cols.div_ceil(64) + size.rows.div_ceil(64),
        }
    }

    /// The heap placements every arm runs at in each round; `None` leaves
    /// the allocator unobserved.
    fn placements(self) -> &'static [Option<Placement>] {
        if self == Self::OrderedLayout {
            &[Some(Placement::Default), Some(Placement::Aligned)]
        } else {
            &[None]
        }
    }
}

/// Part A, every round of which runs first, holds the default and the smallest
/// budget per first-stripe table count; part B holds the other distinct schedules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    A,
    B,
}

/// One round of one part's arms for one shape and size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Unit {
    part: Part,
    shape: Shape,
    #[serde(flatten)]
    size: Size,
    round: usize,
}

/// An explicit schedule. `None` selects the library default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Schedule {
    bits: usize,
    /// Tables in the first stripe; later stripes, with shorter rows, may get more.
    tables: usize,
    budget: usize,
}

#[derive(Clone, Copy)]
struct Caches {
    l1d: usize,
    l2: usize,
}

/// An inclusive range of table widths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Widths {
    first: usize,
    last: usize,
}

impl Widths {
    fn range(self) -> std::ops::RangeInclusive<usize> {
        self.first..=self.last
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Configuration {
    mode: Mode,
    sizes: Vec<Size>,
    /// Table widths replacing the mode's own.
    widths: Option<Widths>,
    rounds: usize,
    target_ns: u64,
    l1d: usize,
    l2: usize,
    l3_share: usize,
    cpus_allowed: String,
    window: bool,
}

impl Configuration {
    fn caches(&self) -> Caches {
        Caches {
            l1d: self.l1d,
            l2: self.l2,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Timing {
    schedule: Option<Schedule>,
    calls: u64,
    ns_per_call: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<Placement>,
    /// Blocks of at least `placement::LARGE` bytes the timed calls allocated,
    /// by start address mod 64 in 8-byte steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    large_offsets: Option<[u64; 8]>,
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

/// `TableSchedule::tables` for every row suffix in words the elimination
/// presents, longest first.
fn tables_map(shape: Shape, size: Size, schedule: Schedule) -> Vec<usize> {
    let schedule = TableSchedule::new(schedule.bits, schedule.budget);
    let stride = shape.stride(size);
    (0..size.cols.div_ceil(64))
        .map(|w| schedule.tables(stride - w))
        .collect()
}

/// The smallest budget of every distinct ascending-elimination schedule at
/// `bits`, including budget 0. Maps are monotone in the budget, so they change
/// only at the budgets `k · 8 · suffix · 2^bits`; past the largest, where every
/// suffix holds the fused maximum, the map no longer changes.
fn ascending_schedules(shape: Shape, size: Size, bits: usize) -> Vec<Schedule> {
    let stride = shape.stride(size);
    let budgets: BTreeSet<usize> = (0..size.cols.div_ceil(64))
        .flat_map(|w| {
            let table = ((stride - w) * 8) << bits;
            (2..).map(move |k| k * table).take_while(move |&budget| {
                TableSchedule::new(bits, budget).tables(stride - w) == budget / table
            })
        })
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
        let map = tables_map(shape, size, schedule);
        if last.as_ref() != Some(&map) {
            schedules.push(schedule);
            last = Some(map);
        }
    }
    schedules
}

/// Part A includes the default and every width. For ascending elimination,
/// fused PLE included, it includes the smallest budget per first-stripe table
/// count, with other distinct ascending schedules in part B.
fn arms(
    part: Part,
    shape: Shape,
    size: Size,
    widths: std::ops::RangeInclusive<usize>,
) -> Vec<Option<Schedule>> {
    let row_bytes = shape.stride(size) * 8;
    let mut arms = if part == Part::A { vec![None] } else { vec![] };
    for bits in widths {
        if shape.is_single_table() {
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
            ascending_schedules(shape, size, bits)
                .into_iter()
                .filter(|s| {
                    let first = s.budget == 0
                        || (s.tables > 1 && s.budget == s.tables * (row_bytes << bits));
                    first == (part == Part::A)
                })
                .map(Some),
        );
    }
    arms
}

/// Every unit in run order: all of part A, then part B.
/// `widths` replaces the shapes' table widths where given.
fn plan(
    mode: Mode,
    sizes: &[Size],
    widths: Option<Widths>,
    rounds: usize,
) -> Vec<(Unit, Vec<Option<Schedule>>)> {
    let mut units = Vec::new();
    for part in [Part::A, Part::B] {
        for &size in sizes {
            for &shape in mode.shapes() {
                let arms = arms(
                    part,
                    shape,
                    size,
                    widths.map_or(shape.widths(), Widths::range),
                );
                if arms.is_empty() {
                    continue;
                }
                for round in 1..=rounds {
                    let unit = Unit {
                        part,
                        shape,
                        size,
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

struct Input {
    matrix: BitMatrix,
    preference: Vec<usize>,
}

/// The first seeded matrix of the cell, full-rank for inversion.
fn input(shape: Shape, size: Size) -> Input {
    // PLE and ordered elimination share inputs; original square seeds stay fixed.
    let input_shape = match shape {
        Shape::Ordered | Shape::PleFused | Shape::OrderedLayout => Shape::Ple,
        _ => shape,
    };
    let seed = SEED
        ^ ((size.rows as u64) << 16)
        ^ (((size.cols ^ size.rows) as u64) << 32)
        ^ ((input_shape as u64) << 8);
    let matrix = (0..)
        .map(|attempt: u64| {
            let mut state = seed ^ attempt;
            let mut matrix = BitMatrix::zeros(size.rows, size.cols);
            for row in 0..size.rows {
                matrix
                    .row_words_mut(row)
                    .fill_with(|| splitmix64(&mut state));
            }
            matrix
        })
        .find(|matrix| shape != Shape::Invert || matrix.rank() == size.rows)
        .expect("a random square matrix is invertible with probability above 1/4");
    let preference = if matches!(shape, Shape::Ordered | Shape::OrderedLayout) {
        (0..size.cols)
            .step_by(2)
            .chain((1..size.cols).step_by(2))
            .collect()
    } else {
        Vec::new()
    };
    Input { matrix, preference }
}

fn call(shape: Shape, input: &Input, schedule: Option<Schedule>) {
    let matrix = black_box(&input.matrix);
    let table = |s: Schedule| TableSchedule::new(s.bits, s.budget);
    match (shape, schedule) {
        (Shape::Rref, None) => drop(black_box(matrix.rref_with_metadata())),
        (Shape::Rref, Some(s)) => drop(black_box(
            matrix.rref_with_schedule(PivotOrder::LeftToRight, table(s)),
        )),
        (Shape::RrefRight, None) => {
            drop(black_box(matrix.rref_with_order(PivotOrder::RightToLeft)))
        }
        (Shape::RrefRight, Some(s)) => drop(black_box(
            matrix.rref_with_schedule(PivotOrder::RightToLeft, table(s)),
        )),
        (Shape::Invert, None) => drop(black_box(matrix.inv())),
        (Shape::Invert, Some(s)) => drop(black_box(matrix.inv_with_schedule(table(s)))),
        (Shape::Ple | Shape::PleFused, None) => drop(black_box(matrix.clone().ple())),
        (Shape::Ple | Shape::PleFused, Some(s)) => {
            drop(black_box(matrix.clone().ple_with_schedule(table(s))))
        }
        (Shape::Ordered | Shape::OrderedLayout, None) => drop(black_box(
            ordered_column_elimination(matrix, black_box(&input.preference))
                .expect("even columns followed by odd columns form a permutation"),
        )),
        (Shape::Ordered | Shape::OrderedLayout, Some(s)) => drop(black_box(
            ordered_column_elimination_with_schedule(
                matrix,
                black_box(&input.preference),
                table(s),
            )
            .expect("even columns followed by odd columns form a permutation"),
        )),
    }
}

/// Calls until `target` has elapsed, at least once.
fn time(shape: Shape, input: &Input, schedule: Option<Schedule>, target: Duration) -> Timing {
    let start = Instant::now();
    let mut calls = 0;
    while calls == 0 || start.elapsed() < target {
        call(shape, input, schedule);
        calls += 1;
    }
    let ns_per_call = start.elapsed().as_nanos() as f64 / calls as f64;
    Timing {
        schedule,
        calls,
        ns_per_call,
        placement: None,
        large_offsets: None,
    }
}

/// [`time`] at `placement`, recording the offsets of the large blocks the
/// calls allocate. An aligned arm whose blocks could not all be placed is an
/// error.
fn time_placed(
    shape: Shape,
    input: &Input,
    schedule: Option<Schedule>,
    target: Duration,
    placement: Option<Placement>,
) -> io::Result<Timing> {
    let Some(placement) = placement else {
        return Ok(time(shape, input, schedule, target));
    };
    let (mut timing, observed) =
        placement::with(placement, || time(shape, input, schedule, target));
    if observed.fallbacks > 0 {
        return Err(io::Error::other(format!(
            "{} large blocks of {shape:?} {} were not placed",
            observed.fallbacks,
            label(schedule)
        )));
    }
    timing.placement = Some(placement);
    timing.large_offsets = Some(observed.by_offset);
    Ok(timing)
}

/// Seconds a full-run round of `arms` timings takes: each runs for `TARGET`
/// or one call, whichever is longer, bounded by the slowest call logged for
/// the cell, plus one warm-up call per placement.
fn estimate(unit: Unit, arms: usize, events: &[Event]) -> f64 {
    let slowest = events
        .iter()
        .filter_map(|event| match event {
            Event::Round { unit: u, timings } if (u.shape, u.size) == (unit.shape, unit.size) => {
                Some(timings)
            }
            _ => None,
        })
        .flatten()
        .map(|timing| timing.ns_per_call / 1e9)
        .fold(0.0, f64::max);
    let placements = unit.shape.placements().len();
    (arms * placements) as f64 * slowest.max(TARGET.as_secs_f64()) + placements as f64 * slowest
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
    mode: Mode,
    order: Option<usize>,
    sizes: Option<Vec<Size>>,
    widths: Option<Widths>,
    /// Labels the run a window result; an indication otherwise.
    window: bool,
    dry_run: bool,
    budget_minutes: Option<u64>,
    last_part: Part,
}

/// `ROWSxCOLS[,ROWSxCOLS...]` with both multiples of 64, so random rows have no padding bits.
fn parse_sizes(list: &str) -> Option<Vec<Size>> {
    list.split(',')
        .map(|item| {
            let (rows, cols) = item.split_once('x')?;
            let (rows, cols) = (rows.parse::<usize>().ok()?, cols.parse::<usize>().ok()?);
            (rows > 0 && cols > 0 && rows % 64 == 0 && cols % 64 == 0)
                .then_some(Size { rows, cols })
        })
        .collect()
}

/// `FIRST-LAST` within the table widths 1 to 10 the other modes sweep.
fn parse_widths(range: &str) -> Option<Widths> {
    let (first, last) = range.split_once('-')?;
    let (first, last) = (first.parse().ok()?, last.parse().ok()?);
    (1 <= first && first <= last && last <= 10).then_some(Widths { first, last })
}

fn parse_args() -> io::Result<Args> {
    let usage = || {
        io::Error::other(
            "usage: elimination-schedule --output DIR \
             [--mode original|ple|ordered|ple-fused|ordered-layout] \
             [--order 64|128|256|512|1024|2048|4096] [--window] [--dry-run] [--budget-minutes N] \
             [--last-part a|b] \
             [--sizes ROWSxCOLS[,ROWSxCOLS...] --widths FIRST-LAST (ordered-layout only)]",
        )
    };
    let (mut output, mut window, mut dry_run, mut budget_minutes) = (None, false, false, None);
    let (mut mode, mut order, mut last_part) = (Mode::default(), None, Part::B);
    let (mut sizes, mut widths) = (None, None);
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--output") => output = Some(PathBuf::from(args.next().ok_or_else(usage)?)),
            Some("--mode") => {
                mode = match args.next().as_deref().and_then(|value| value.to_str()) {
                    Some("original") => Mode::Original,
                    Some("ple") => Mode::Ple,
                    Some("ordered") => Mode::Ordered,
                    Some("ple-fused") => Mode::PleFused,
                    Some("ordered-layout") => Mode::OrderedLayout,
                    _ => return Err(usage()),
                };
            }
            Some("--last-part") => {
                last_part = match args.next().as_deref().and_then(|value| value.to_str()) {
                    Some("a") => Part::A,
                    Some("b") => Part::B,
                    _ => return Err(usage()),
                };
            }
            Some("--order") => {
                order = Some(
                    args.next()
                        .as_deref()
                        .and_then(|value| value.to_str())
                        .and_then(|value| value.parse().ok())
                        .filter(|value| ORDERS.contains(value))
                        .ok_or_else(usage)?,
                );
            }
            Some("--sizes") => {
                sizes = Some(
                    args.next()
                        .as_deref()
                        .and_then(|value| value.to_str())
                        .and_then(parse_sizes)
                        .ok_or_else(usage)?,
                );
            }
            Some("--widths") => {
                widths = Some(
                    args.next()
                        .as_deref()
                        .and_then(|value| value.to_str())
                        .and_then(parse_widths)
                        .ok_or_else(usage)?,
                );
            }
            Some("--window") => window = true,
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
    if (sizes.is_some() || widths.is_some()) && (mode != Mode::OrderedLayout || order.is_some()) {
        return Err(usage());
    }
    Ok(Args {
        output: output.ok_or_else(usage)?,
        mode,
        order,
        sizes,
        widths,
        window,
        dry_run,
        budget_minutes,
        last_part,
    })
}

/// The schedule the library default runs, where one exists.
fn library_default(shape: Shape, size: Size) -> Option<TableSchedule> {
    let (rows, cols) = (size.rows, size.cols);
    match shape {
        Shape::Rref => Some(TableSchedule::for_shape(rows, cols)),
        Shape::Ple | Shape::PleFused => Some(TableSchedule::for_trailing_rows(rows, cols)),
        Shape::RrefRight => Some(TableSchedule::for_right_pivot(rows, cols)),
        Shape::Invert if invert_route(rows) == InvertRoute::Scalar => None,
        Shape::Invert => Some(TableSchedule::for_shape(rows, 2 * cols)),
        Shape::Ordered | Shape::OrderedLayout => None,
    }
}

fn default_schedule(shape: Shape, size: Size) -> String {
    match (shape, library_default(shape, size)) {
        (Shape::Invert, None) => "scalar".into(),
        (_, None) => "library default".into(),
        (_, Some(schedule)) if shape.is_single_table() => {
            format!("b{} budget {}", schedule.table_bits, schedule.table_bytes)
        }
        (_, Some(schedule)) => format!(
            "b{} T{} budget {}",
            schedule.table_bits,
            schedule.tables(shape.stride(size)),
            schedule.table_bytes
        ),
    }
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
                let key = (
                    unit.shape,
                    unit.size,
                    unit.part,
                    timing.schedule,
                    timing.placement,
                );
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
    let sizes = &configuration.sizes;
    for &shape in configuration.mode.shapes() {
        if shape == Shape::OrderedLayout {
            out += &layout_summary(sizes, configuration.widths, &stats, events);
            continue;
        }
        out += &format!(
            "\n## {shape:?}\n\n| Rows × cols | Default schedule | Default | Best | Best arm | Default/best |\n|---:|---|---:|---:|---|---:|\n"
        );
        for &size in sizes {
            let Some(default) = stats.get(&(shape, size, Part::A, None, None)) else {
                continue;
            };
            let (best_key, best) = stats
                .iter()
                .filter(|(key, _)| key.0 == shape && key.1 == size)
                .min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
                .expect("the default arm is present");
            out += &format!(
                "| {size} | {} | {:.1} | {:.1} | {} | {:.2} |\n",
                default_schedule(shape, size),
                default.0,
                best.0,
                label(best_key.3),
                default.0 / best.0
            );
        }
        out += "\nPart A, by first-stripe table count T:\n\n| Rows × cols | T |";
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
        for &size in sizes {
            for &tables in &counts {
                let cells: Vec<_> = (1..=10)
                    .map(|bits| {
                        stats
                            .iter()
                            .find(|(key, _)| {
                                (key.0, key.1, key.2) == (shape, size, Part::A)
                                    && key.3.is_some_and(|s| (s.bits, s.tables) == (bits, tables))
                            })
                            .map_or(" |".into(), |(_, (median, min, max))| {
                                format!(" {median:.1} [{min:.1}, {max:.1}] |")
                            })
                    })
                    .collect();
                if cells.iter().any(|cell| cell != " |") {
                    out += &format!("| {size} | {tables} |{}\n", cells.concat());
                }
            }
        }
        if shape.is_single_table() {
            continue;
        }
        out += "\nPart B, the best arm per width as median, first-stripe count and budget, \
                over the arms timed:\n\n| Rows × cols | Arms |";
        out += &(1..=10)
            .map(|bits| format!(" b{bits} |"))
            .collect::<String>();
        out += "\n|---:|---:|";
        out += &"---|".repeat(10);
        out.push('\n');
        for &size in sizes {
            let cell = stats
                .iter()
                .filter(|(key, _)| (key.0, key.1, key.2) == (shape, size, Part::B));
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
            out += &format!("| {size} | {arms} |{cells}\n");
        }
        if shape == Shape::PleFused {
            out += &fit_table(shape, sizes, configuration.caches(), &stats, plan);
        }
    }
    out
}

/// Median, min and max in µs per call, by shape, size, part, schedule and
/// placement.
type Stats = BTreeMap<(Shape, Size, Part, Option<Schedule>, Option<Placement>), (f64, f64, f64)>;

/// One row per timed arm, in the terms of a width and fused-count rule.
fn fit_table(
    shape: Shape,
    sizes: &[Size],
    caches: Caches,
    stats: &Stats,
    plan: &[(Unit, Vec<Option<Schedule>>)],
) -> String {
    let mut out = format!(
        "\n### Fit table\n\n\
         One row per timed arm. $m$ is the row count, $r = 8\\lceil n/64\\rceil$ the row \
         bytes and $r2^b$ one full-width table. T is the table count on the first stripe's \
         suffix ($r$) and on a one-word suffix; the budget is shown against L1d ({} B) and \
         L2 ({} B). The ratio is to the fastest arm of the size.\n",
        caches.l1d, caches.l2
    );
    for &size in sizes {
        let rows: Vec<_> = stats
            .iter()
            .filter(|(key, _)| (key.0, key.1) == (shape, size))
            .collect();
        let Some(best) = rows.iter().map(|(_, s)| s.0).min_by(f64::total_cmp) else {
            continue;
        };
        let count = |part| {
            plan.iter()
                .find(|(unit, _)| (unit.part, unit.shape, unit.size) == (part, shape, size))
                .map_or(0, |(_, arms)| arms.len())
        };
        let r = shape.stride(size) * 8;
        out += &format!(
            "\n#### {size}: m = {}, r = {r} B, m·r = {} B ({:.3} L2); \
             arms in part A {}, in part B {}\n\n\
             | Arm | b | T first | T last | Budget | /L1d | /L2 | r2^b/L2 | µs median [min, max] | /best |\n\
             |---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",
            size.rows,
            size.rows * r,
            (size.rows * r) as f64 / caches.l2 as f64,
            count(Part::A),
            count(Part::B),
        );
        for ((_, _, part, schedule, _), (median, min, max)) in rows {
            let (arm, schedule) = match schedule {
                None => (
                    "default",
                    library_default(shape, size).expect("PLE has a schedule default"),
                ),
                Some(s) => (
                    if *part == Part::A { "A" } else { "B" },
                    TableSchedule::new(s.bits, s.budget),
                ),
            };
            let bits = schedule.table_bits;
            out += &format!(
                "| {arm} | {bits} | {} | {} | {} | {:.3} | {:.3} | {:.3} | {median:.1} [{min:.1}, {max:.1}] | {:.3} |\n",
                schedule.tables(r / 8),
                schedule.tables(1),
                schedule.table_bytes,
                schedule.table_bytes as f64 / caches.l1d as f64,
                schedule.table_bytes as f64 / caches.l2 as f64,
                (r << bits) as f64 / caches.l2 as f64,
                median / best,
            );
        }
    }
    out
}

/// Each arm's cells at both placements, and per placement each arm against
/// the fastest with whether their ranges are disjoint.
fn layout_summary(
    sizes: &[Size],
    widths: Option<Widths>,
    stats: &Stats,
    events: &[Event],
) -> String {
    let shape = Shape::OrderedLayout;
    let arms_of = |size| {
        arms(
            Part::A,
            shape,
            size,
            widths.map_or(shape.widths(), Widths::range),
        )
    };
    // Large-block offsets mod 64 per arm and placement, over every round.
    let mut offsets: BTreeMap<(Size, Option<Schedule>, Option<Placement>), BTreeSet<usize>> =
        BTreeMap::new();
    for event in events {
        if let Event::Round { unit, timings } = event {
            for timing in timings {
                let seen = offsets
                    .entry((unit.size, timing.schedule, timing.placement))
                    .or_default();
                for (step, &count) in timing.large_offsets.iter().flatten().enumerate() {
                    if count > 0 {
                        seen.insert(8 * step);
                    }
                }
            }
        }
    }
    let label =
        |schedule: Option<Schedule>| schedule.map_or("default".into(), |s| format!("b{}", s.bits));
    let cell = |key| {
        stats.get(&key).map_or("–".into(), |(median, min, max)| {
            format!("{median:.1} [{min:.1}, {max:.1}]")
        })
    };
    let placements = shape.placements();
    let mut out = String::from(
        "\n## Ordered elimination in matched layouts\n\n\
         Every arm runs at both placements in each round. Default is the system allocation; \
         aligned starts every block of at least 4096 bytes on a 64-byte boundary. Offsets are \
         the start addresses mod 64 of those blocks over the timed calls. The default arm is \
         the library's current width.\n\n\
         | Rows × cols | Arm | Default placement | Offsets | Aligned placement | Offsets | Aligned/default |\n\
         |---:|---|---:|---|---:|---|---:|\n",
    );
    for &size in sizes {
        for schedule in arms_of(size) {
            let key = |placement| (shape, size, Part::A, schedule, placement);
            let seen = |placement| {
                offsets
                    .get(&(size, schedule, placement))
                    .map_or("–".into(), |set| {
                        set.iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
            };
            let ratio = match (
                stats.get(&key(placements[0])),
                stats.get(&key(placements[1])),
            ) {
                (Some(default), Some(aligned)) => format!("{:.3}", aligned.0 / default.0),
                _ => "–".into(),
            };
            out += &format!(
                "| {size} | {} | {} | {} | {} | {} | {ratio} |\n",
                label(schedule),
                cell(key(placements[0])),
                seen(placements[0]),
                cell(key(placements[1])),
                seen(placements[1]),
            );
        }
    }
    out += "\nPer placement, each arm's median over the fastest arm's; * marks ranges disjoint \
            from the fastest arm's.\n\n| Rows × cols | Placement | Fastest |";
    let columns = sizes.first().map_or_else(Vec::new, |&size| arms_of(size));
    for &schedule in &columns {
        out += &format!(" {} |", label(schedule));
    }
    out += "\n|---:|---|---|";
    out += &"---:|".repeat(columns.len());
    out.push('\n');
    for &size in sizes {
        for &placement in placements {
            let cells: Vec<_> = arms_of(size)
                .into_iter()
                .filter_map(|schedule| {
                    stats
                        .get(&(shape, size, Part::A, schedule, placement))
                        .map(|stat| (schedule, *stat))
                })
                .collect();
            let Some(&(fastest, best)) = cells.iter().min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
            else {
                continue;
            };
            out += &format!(
                "| {size} | {:?} | {} |",
                placement.expect("layout arms are placed"),
                label(fastest)
            );
            for (_, (median, min, max)) in &cells {
                let disjoint = *min > best.2 || *max < best.1;
                out += &format!(
                    " {:.3}{} |",
                    median / best.0,
                    if disjoint { "*" } else { "" }
                );
            }
            out.push('\n');
        }
    }
    out
}

/// Prints arm counts and full-run estimates per part, shape and size, from
/// the one call per arm a dry run times. A unit the dry run left untimed is
/// estimated from its cell's slowest timed call, marked `~`.
fn report_dry_run(events: &[Event], plan: &[(Unit, Vec<Option<Schedule>>)]) {
    let target = TARGET.as_secs_f64();
    let mut seconds: BTreeMap<(Part, Shape, Size), f64> = BTreeMap::new();
    for event in events {
        if let Event::Round { unit, timings } = event {
            let round: f64 = timings
                .iter()
                .map(|timing| (timing.ns_per_call / 1e9).max(target))
                .sum();
            *seconds
                .entry((unit.part, unit.shape, unit.size))
                .or_default() += round;
        }
    }
    println!("part shape size arms round_min full_min");
    let mut totals: BTreeMap<Part, (usize, f64, f64, bool)> = BTreeMap::new();
    for (unit, arms) in plan.iter().filter(|(unit, _)| unit.round == 1) {
        let timed = seconds.get(&(unit.part, unit.shape, unit.size)).copied();
        let round = timed.unwrap_or_else(|| estimate(*unit, arms.len(), events));
        let mark = if timed.is_some() { "" } else { "~" };
        let total = totals.entry(unit.part).or_default();
        total.0 += arms.len();
        total.1 = total.1.max(round);
        total.2 += ROUNDS as f64 * round;
        total.3 |= timed.is_none();
        println!(
            "{:?} {:?} {} {} {mark}{:.1} {mark}{:.1}",
            unit.part,
            unit.shape,
            unit.size,
            arms.len(),
            round / 60.0,
            ROUNDS as f64 * round / 60.0,
        );
    }
    for (part, (arms, largest, full, untimed)) in totals {
        println!(
            "part {part:?}: {arms} arms; largest unit {:.1} min; estimated full run {:.1} min{}",
            largest / 60.0,
            full / 60.0,
            if untimed {
                ", partly from untimed units"
            } else {
                ""
            }
        );
    }
}

fn run() -> io::Result<()> {
    let Args {
        output,
        mode,
        order,
        sizes,
        widths,
        window,
        dry_run,
        budget_minutes,
        last_part,
    } = parse_args()?;
    let started = Instant::now();
    let cpus = cpus_allowed()?;
    // A dry run times one call per arm, from which a full run is estimated.
    let (rounds, target) = if dry_run {
        (1, Duration::ZERO)
    } else {
        (ROUNDS, TARGET)
    };
    let sizes = sizes.unwrap_or_else(|| mode.sizes(order));
    let caches = host_caches();
    let configuration = Configuration {
        mode,
        sizes,
        widths,
        rounds,
        target_ns: target.as_nanos() as u64,
        l1d: caches.l1d,
        l2: caches.l2,
        l3_share: l3_share(&cpus)?,
        cpus_allowed: cpus,
        window,
    };
    let plan = plan(mode, &configuration.sizes, configuration.widths, rounds);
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
    // A dry run's clock says nothing about a full run, so it counts the
    // estimates of the units it has timed instead.
    let mut estimated = 0.0;
    let mut cell_input: Option<((Shape, Size), Input)> = None;
    let pending = plan.iter().filter(|(unit, _)| !done.contains(unit));
    for (started_units, (unit, arms)) in pending.enumerate() {
        if unit.part > last_part {
            break;
        }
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
        let cell = (unit.shape, unit.size);
        if cell_input.as_ref().is_none_or(|(key, _)| *key != cell) {
            cell_input = Some((cell, input(unit.shape, unit.size)));
        }
        let (_, input) = cell_input.as_ref().expect("the cell's input is built");
        let mut arms = arms.clone();
        let mut placements = unit.shape.placements().to_vec();
        if unit.round % 2 == 0 {
            arms.reverse();
            placements.reverse();
        }
        let mut timings = Vec::with_capacity(arms.len() * placements.len());
        for placement in placements {
            let warm_up = || call(unit.shape, input, arms[0]);
            match placement {
                Some(placement) => {
                    let _ = placement::with(placement, warm_up);
                }
                None => warm_up(),
            }
            for &schedule in &arms {
                timings.push(time_placed(unit.shape, input, schedule, target, placement)?);
            }
        }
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

    /// The enumeration of ef2769609, verbatim.
    fn ef2769609_arms(shape: Shape, order: usize, l3_share: usize) -> Vec<Option<Schedule>> {
        let row_bytes = match shape {
            Shape::Rref | Shape::RrefRight => order / 8,
            Shape::Invert => order / 4,
            _ => unreachable!("only the original shapes are in the reference enumeration"),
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

    /// Without ef2769609's per-core L3 cap, part A is its enumeration.
    #[test]
    fn part_a_is_the_ef2769609_enumeration() {
        for &shape in Mode::Original.shapes() {
            for order in ORDERS {
                assert_eq!(
                    arms(Part::A, shape, Size::square(order), shape.widths()),
                    ef2769609_arms(shape, order, usize::MAX),
                    "{shape:?} {order}"
                );
            }
        }
    }

    #[test]
    fn budgets_diverging_after_the_first_stripe_are_distinct_arms() {
        let size = Size::square(128);
        let all = ascending_schedules(Shape::Rref, size, 4);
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
            arms(Part::B, Shape::Rref, size, Shape::Rref.widths()).contains(&Some(Schedule {
                bits: 4,
                tables: 2,
                budget: 640
            }))
        );
    }

    #[test]
    fn every_arm_has_a_distinct_map() {
        for (shape, sizes) in [
            (Shape::Rref, Mode::Original.sizes(None)),
            (Shape::Invert, Mode::Original.sizes(None)),
            (Shape::PleFused, Mode::PleFused.sizes(None)),
        ] {
            for size in sizes {
                let mut maps = BTreeSet::new();
                for part in [Part::A, Part::B] {
                    for schedule in arms(part, shape, size, shape.widths())
                        .into_iter()
                        .flatten()
                    {
                        assert!(
                            maps.insert((schedule.bits, tables_map(shape, size, schedule))),
                            "{shape:?} {size} {schedule:?}"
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
                let size = Size::square(order);
                for bits in 1..=10 {
                    let schedules = ascending_schedules(shape, size, bits);
                    let step = (8 << bits) / 4;
                    for budget in (0..=9 * shape.stride(size) * (8 << bits)).step_by(step) {
                        let map = tables_map(
                            shape,
                            size,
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
                            tables_map(shape, size, *arm),
                            map,
                            "{shape:?} {order} b{bits} {budget}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn new_modes_sweep_every_width_once_per_size_and_round() {
        for (mode, shape) in [(Mode::Ple, Shape::Ple), (Mode::Ordered, Shape::Ordered)] {
            let sizes = mode.sizes(None);
            assert!(ORDERS.into_iter().all(|n| sizes.contains(&Size::square(n))));
            assert!(RECTANGLES.iter().all(|size| sizes.contains(size)));
            assert_eq!(mode.sizes(Some(64)), vec![Size::square(64)]);
            let plan = plan(mode, &sizes, None, ROUNDS);
            assert_eq!(plan.len(), sizes.len() * ROUNDS);
            let mut units = BTreeSet::new();
            for (unit, arms) in plan {
                assert!(units.insert(unit));
                assert_eq!(unit.part, Part::A);
                assert_eq!(unit.shape, shape);
                assert_eq!(arms[0], None);
                let row_bytes = match mode {
                    Mode::Ple => unit.size.cols / 8,
                    Mode::Ordered => (unit.size.cols + unit.size.rows) / 8,
                    _ => unreachable!(),
                };
                assert!(arms
                    .into_iter()
                    .skip(1)
                    .eq((1..=10).map(|bits| Some(Schedule {
                        bits,
                        tables: 1,
                        budget: row_bytes << bits,
                    }))));
            }
        }
    }

    #[test]
    fn fused_ple_part_a_holds_every_first_stripe_count_and_part_b_the_other_maps() {
        for size in Mode::PleFused.sizes(None) {
            let shape = Shape::PleFused;
            let stride = size.cols / 64;
            let a = arms(Part::A, shape, size, shape.widths());
            let b = arms(Part::B, shape, size, shape.widths());
            assert_eq!(a[0], None);
            for bits in 1..=10 {
                let width = |arms: &[Option<Schedule>]| -> Vec<Schedule> {
                    arms.iter()
                        .flatten()
                        .filter(|s| s.bits == bits)
                        .copied()
                        .collect()
                };
                let counts: Vec<_> = width(&a).iter().map(|s| s.tables).collect();
                let fused = TableSchedule::new(bits, usize::MAX).tables(stride);
                assert!(counts.into_iter().eq(1..=fused), "{size} b{bits}");
                let mut all: Vec<_> = width(&a).into_iter().chain(width(&b)).collect();
                all.sort();
                let mut expected = ascending_schedules(shape, size, bits);
                expected.sort();
                assert_eq!(all, expected, "{size} b{bits}");
            }
        }
    }

    #[test]
    fn ordered_layout_times_the_contested_widths_at_both_placements() {
        let sizes = Mode::OrderedLayout.sizes(None);
        assert_eq!(sizes, LAYOUT_SIZES);
        let plan = plan(Mode::OrderedLayout, &sizes, None, ROUNDS);
        assert_eq!(plan.len(), sizes.len() * ROUNDS);
        for (unit, arms) in plan {
            assert_eq!(unit.part, Part::A);
            let row_bytes = (unit.size.cols + unit.size.rows) / 8;
            assert!(arms
                .into_iter()
                .eq([None].into_iter().chain((7..=9).map(|bits| Some(Schedule {
                    bits,
                    tables: 1,
                    budget: row_bytes << bits,
                })))));
        }
        assert_eq!(
            Shape::OrderedLayout.placements(),
            [Some(Placement::Default), Some(Placement::Aligned)]
        );
    }

    #[test]
    fn ordered_layout_takes_its_sizes_and_widths_from_options() {
        let sizes = parse_sizes("512x512,1024x4096").unwrap();
        assert_eq!(
            sizes,
            [
                Size::square(512),
                Size {
                    rows: 1024,
                    cols: 4096
                }
            ]
        );
        let widths = parse_widths("6-8").unwrap();
        let plan = plan(Mode::OrderedLayout, &sizes, Some(widths), 2);
        assert_eq!(plan.len(), sizes.len() * 2);
        for (unit, arms) in plan {
            let row_bytes = (unit.size.cols + unit.size.rows) / 8;
            assert!(arms
                .into_iter()
                .eq([None].into_iter().chain((6..=8).map(|bits| Some(Schedule {
                    bits,
                    tables: 1,
                    budget: row_bytes << bits,
                })))));
        }
        for bad in ["512", "512x", "100x100", "0x64", "512x512,"] {
            assert_eq!(parse_sizes(bad), None, "{bad}");
        }
        for bad in ["6", "8-6", "0-3", "7-11", "a-b"] {
            assert_eq!(parse_widths(bad), None, "{bad}");
        }
    }
}

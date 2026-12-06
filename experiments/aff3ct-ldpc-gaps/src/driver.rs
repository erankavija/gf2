//! Shared pinned-worker cell lifecycle and post-timing observations.

use crate::arm::{self, ArmRequest, ConversionCosts, PairPosition, Quality, WindowRecord};
use crate::pool::{self, process_threads};
use crate::workload::{median_u64, verify_workers, Threads, Workload};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Empty dispatches the untimed probe times after the last window.
pub const DISPATCH_PROBES: usize = 101;

/// What a steady-state cell measured.
pub struct CellRun {
    pub windows: Vec<WindowRecord>,
    pub conversion: ConversionCosts,
    pub workers_observed: u32,
    pub threads: Threads,
}

/// Runs one steady-state cell on one pinned worker per requested CPU.
///
/// Setup runs from `setup_start` until every worker has built its state with
/// `init`. Each timed call dispatches `body` to every worker; the dispatch is
/// part of the call. After the windows, an untimed probe times
/// [`DISPATCH_PROBES`] dispatches of an empty body and reports their median
/// as the dispatch cost. `pack_ns` is the arm's untimed per-batch conversion
/// probe, or zero when the conversion happens inside the decoder call.
///
/// A request with role [`PairPosition::Validation`] runs one untimed dispatch and no
/// probe, returns no windows, and applies every placement and decision check,
/// so an arm can be exercised end to end without a timing run. `observe` runs
/// once per verified worker after the pool has stopped, in both roles. The
/// placement report and `observe` write their lines to `diagnostics`.
///
/// # Errors
///
/// Returns an error when the pool fails or any worker violates its placement
/// or decodes other than the prepared quality records, or `observe` fails.
#[allow(clippy::too_many_arguments)]
pub fn run_cell<S, I, B, D, O>(
    arm_name: &str,
    request: &ArmRequest,
    workload: &Workload,
    quality: &Quality,
    diagnostics: &mut dyn Write,
    setup_start: Instant,
    pack_ns: u64,
    init: I,
    body: B,
    decisions: D,
    mut observe: O,
) -> Result<CellRun, String>
where
    S: Send,
    I: Fn(usize) -> Result<S, String> + Sync,
    B: Fn(&mut S) + Sync,
    D: Fn(&S) -> &[u8],
    O: FnMut(usize, &S, &mut dyn Write) -> Result<(), String>,
{
    let empty = AtomicBool::new(false);
    let validation = request.role == PairPosition::Validation;
    let (measured, finished) = pool::run(
        &request.cpus,
        init,
        |_, state| {
            if !empty.load(Ordering::Acquire) {
                body(state);
            }
        },
        |dispatch| {
            let setup_ns = setup_start.elapsed().as_nanos() as u64;
            let ready = process_threads();
            let mut calls = 0u64;
            if validation {
                dispatch.call();
                calls += 1;
                let threads = Threads {
                    ready,
                    after: process_threads(),
                };
                return (Vec::new(), setup_ns, threads, calls, 0);
            }
            let windows = arm::timing_windows(request, &mut |_bank| {
                dispatch.call();
                calls += 1;
            });
            let threads = Threads {
                ready,
                after: process_threads(),
            };
            empty.store(true, Ordering::Release);
            let mut rounds = Vec::with_capacity(DISPATCH_PROBES);
            for _ in 0..DISPATCH_PROBES {
                let start = Instant::now();
                dispatch.call();
                rounds.push(start.elapsed().as_nanos() as u64);
                calls += 1;
            }
            (windows, setup_ns, threads, calls, median_u64(rounds))
        },
    )?;
    let (windows, setup_ns, threads, calls, dispatch_ns) = measured;
    let workers_observed = verify_workers(
        arm_name,
        &finished,
        calls,
        threads,
        decisions,
        workload,
        quality,
        diagnostics,
    )?;
    for done in &finished {
        observe(done.observation.worker, &done.state, diagnostics)?;
    }
    Ok(CellRun {
        windows,
        conversion: ConversionCosts {
            setup_ns,
            pack_ns,
            // Decisions are extracted inside every timed call; there is no
            // separate unpack stage.
            unpack_ns: 0,
            // The batch is recorded data already resident in memory.
            batch_fill_ns: 0,
            dispatch_ns,
        },
        workers_observed,
        threads,
    })
}

/// How an untimed iteration observation was obtained.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IterationSource {
    Direct,
    ReplayDerived,
}

/// Journals counts in frame order for one worker's repeatedly decoded prefix.
///
/// The vector describes the final call's prefix, not every repeated invocation.
/// Call only after the worker pool has stopped.
///
/// # Errors
///
/// Returns an error when writing to `diagnostics` fails.
pub fn report_iterations(
    arm: &str,
    worker: usize,
    source: IterationSource,
    iterations: &[u32],
    diagnostics: &mut dyn Write,
) -> Result<(), String> {
    writeln!(
        diagnostics,
        "{}",
        serde_json::json!({
            "kind": "frame-iterations",
            "arm": arm,
            "worker": worker,
            "source": source,
            "scope": "repeated-prefix",
            "first_frame": 0,
            "iterations": iterations,
        })
    )
    .map_err(|error| error.to_string())
}

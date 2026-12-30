//! Throughput of one decoder configuration over a recorded bundle, outside the
//! campaign lifecycle: the argument shape, pinned warm and timed call loop and
//! JSON line shared by `gf2-fast-bench` and `aff3ct-fast-bench`.

use crate::arm::DecoderCase;
use crate::bundle::BundleManifest;
use crate::pool::{physical_first_cpus, pin_current_thread};
use crate::workload::{median_u64, Workload};
use std::io::Write;
use std::time::Instant;

/// Iteration cap of the gf2 flooding routes with explicit settings.
pub const ITERATION_CAP: u32 = 50;
/// Normalized min-sum factor of the gf2 flooding routes with explicit settings,
/// and a factor of the AFF3CT candidates.
pub const NORMALIZATION: f32 = 0.75;
/// Untimed calls of each worker before its timed calls.
pub const WARM_CALLS: usize = 2;

/// Worker placement of a timed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pinning {
    /// Worker `i` pinned to the `i`-th CPU of [`physical_first_cpus`].
    Pinned,
    /// Workers left to the scheduler.
    Unpinned,
}

impl Pinning {
    /// Parses `pinned` or `unpinned`.
    ///
    /// # Errors
    ///
    /// Returns an error for another word.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "pinned" => Ok(Self::Pinned),
            "unpinned" => Ok(Self::Unpinned),
            other => Err(format!("PINNING is pinned or unpinned, not {other}")),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Unpinned => "unpinned",
        }
    }
}

/// The frames each call of each worker decodes. They depend on the bundle's
/// size, the cell, the worker and the call index alone, so every decoder of a
/// cell decodes the same ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slices {
    /// First frames of neighbouring workers lie this far apart.
    stride: usize,
    /// Batches a worker cycles through.
    batches: usize,
    batch: usize,
}

impl Slices {
    /// Gives each of `workers` an equal share of `frames` frames.
    ///
    /// # Errors
    ///
    /// Returns an error when a share holds no whole batch, or a single frame.
    pub fn new(frames: usize, workers: usize, batch: usize) -> Result<Self, String> {
        let stride = frames / workers;
        // One frame's iteration count would stand for the whole reading.
        let least = batch.max(2);
        if stride < least {
            return Err(format!(
                "{workers} workers with batches of {batch} need {} frames; the bundle holds {frames}",
                workers * least
            ));
        }
        Ok(Self {
            stride,
            batches: stride / batch,
            batch,
        })
    }

    /// First frame of call `call` of worker `worker`, warm-up calls included.
    #[must_use]
    pub fn first(&self, worker: usize, call: usize) -> usize {
        worker * self.stride + call % self.batches * self.batch
    }
}

/// The timed calls of one run in nanoseconds, by worker and in call order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallTimes(pub Vec<Vec<u64>>);

impl CallTimes {
    /// The median over workers of each worker's median call time.
    #[must_use]
    pub fn median(&self) -> u64 {
        median_u64(self.0.iter().cloned().map(median_u64).collect())
    }
}

/// One configuration a comparison cell runs or leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// `KIND SIMD PRECISION` of [`FastCell`].
    pub words: [String; 3],
    /// Why the cell leaves the configuration out.
    pub excluded: Option<String>,
}

/// Writes one line per candidate: its words, a tab, and the reason of an
/// excluded one.
///
/// # Errors
///
/// Returns an error when writing to `out` fails.
pub fn write_candidates(candidates: &[Candidate], out: &mut dyn Write) -> Result<(), String> {
    for candidate in candidates {
        let reason = candidate.excluded.as_deref().unwrap_or_default();
        writeln!(out, "{}\t{reason}", candidate.words.join(" ")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS PINNING`.
pub struct FastCell {
    pub bundle: String,
    pub code: String,
    pub kind: String,
    /// `none` or a vector backend name.
    pub simd: String,
    pub precision: String,
    pub workers: usize,
    pub batch: usize,
    pub calls: usize,
    pub pinning: Pinning,
}

fn positive(text: &str, what: &str) -> Result<usize, String> {
    text.parse()
        .ok()
        .filter(|&value| value > 0)
        .ok_or(format!("{what} is a positive integer, not {text}"))
}

impl FastCell {
    /// Parses the nine positional arguments.
    ///
    /// # Errors
    ///
    /// Returns the usage on another argument count, and an error for a
    /// non-positive count, an unknown pinning, or a single timed call of a
    /// single frame, whose iteration count would stand for the whole reading.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let [bundle, code, kind, simd, precision, workers, batch, calls, pinning] = args else {
            return Err(
                "usage: BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS PINNING".to_owned(),
            );
        };
        let cell = Self {
            bundle: bundle.clone(),
            code: code.clone(),
            kind: kind.clone(),
            simd: simd.clone(),
            precision: precision.clone(),
            workers: positive(workers, "WORKERS")?,
            batch: positive(batch, "BATCH")?,
            calls: positive(calls, "CALLS")?,
            pinning: Pinning::parse(pinning)?,
        };
        if cell.batch == 1 && cell.calls == 1 {
            return Err("batch 1 needs at least 2 timed calls".to_owned());
        }
        Ok(cell)
    }

    /// Loads the bundle of the cell.
    ///
    /// # Errors
    ///
    /// As [`load`].
    pub fn load(&self) -> Result<Workload, String> {
        load(&self.bundle, &self.code, self.batch)
    }

    /// Runs `init` and then [`WARM_CALLS`] and `calls` calls of `call` on
    /// each of `workers` threads placed as `pinning` says, and returns the
    /// timed calls with the workers in index order. `call` receives the first
    /// of the `batch` frames that `slices` gives it. Timed calls start
    /// together.
    ///
    /// # Errors
    ///
    /// Returns an error when the host has fewer CPUs than pinned workers,
    /// when pinning or `init` fails, or when a worker panics.
    pub fn time_calls<W: Send>(
        &self,
        slices: &Slices,
        init: impl Fn(usize) -> Result<W, String> + Sync,
        call: impl Fn(&mut W, usize) + Sync,
    ) -> Result<(CallTimes, Vec<W>), String> {
        let cpus = match self.pinning {
            Pinning::Pinned => {
                let cpus = physical_first_cpus()?;
                if cpus.len() < self.workers {
                    return Err(format!(
                        "{} pinned workers on {} CPUs",
                        self.workers,
                        cpus.len()
                    ));
                }
                Some(cpus)
            }
            Pinning::Unpinned => None,
        };
        let start = std::sync::Barrier::new(self.workers);
        let timed = std::sync::Barrier::new(self.workers);
        let (times, workers) = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..self.workers)
                .map(|index| {
                    let (init, call, start, timed, cpus) = (&init, &call, &start, &timed, &cpus);
                    scope.spawn(move || -> Result<(Vec<u64>, W), String> {
                        // Every worker reaches both barriers, so one failure
                        // cannot leave the others waiting. The second one
                        // starts the timed calls of all workers together, so
                        // none is timed while another still warms up.
                        let worker = match cpus {
                            Some(cpus) => pin_current_thread(cpus[index]).map(drop),
                            None => Ok(()),
                        }
                        .and_then(|()| init(index));
                        start.wait();
                        let mut worker = match worker {
                            Ok(mut worker) => {
                                for warm in 0..WARM_CALLS {
                                    call(&mut worker, slices.first(index, warm));
                                }
                                timed.wait();
                                worker
                            }
                            Err(error) => {
                                timed.wait();
                                return Err(error);
                            }
                        };
                        let nanoseconds = (0..self.calls)
                            .map(|nth| {
                                let first = slices.first(index, WARM_CALLS + nth);
                                let begin = Instant::now();
                                call(&mut worker, first);
                                begin.elapsed().as_nanos() as u64
                            })
                            .collect();
                        Ok((nanoseconds, worker))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().map_err(|_| "a worker panicked".to_owned())?)
                .collect::<Result<(Vec<_>, Vec<W>), String>>()
        })?;
        Ok((CallTimes(times), workers))
    }

    /// Writes the cell's JSON line to `out`. `counted` holds the frames of an
    /// untimed quality pass over the bundle of `manifest` and how many of them
    /// decode with an information-bit error; a run without the pass writes
    /// both as null. `settings` holds what the decoder reports of itself. The
    /// line keeps every timed call, by worker and in call order.
    ///
    /// # Errors
    ///
    /// Returns an error when writing to `out` fails.
    #[allow(clippy::too_many_arguments)]
    pub fn report(
        &self,
        manifest: &BundleManifest,
        decoder: &str,
        iteration_cap: usize,
        times: &CallTimes,
        counted: Option<(usize, usize)>,
        settings: &serde_json::Value,
        out: &mut dyn Write,
    ) -> Result<(), String> {
        let median_call_ns = times.median();
        let frames_per_second = (self.workers * self.batch) as f64 / (median_call_ns as f64 * 1e-9);
        writeln!(
            out,
            "{}",
            serde_json::json!({
                "decoder": decoder,
                "iteration_cap": iteration_cap,
                "kind": self.kind,
                "simd": self.simd,
                "precision": self.precision,
                "code": self.code,
                "workers": self.workers,
                "batch": self.batch,
                "calls": self.calls,
                "pinning": self.pinning.as_str(),
                "call_ns": times.0,
                "median_call_ns": median_call_ns,
                "frames_per_second": frames_per_second,
                "info_mbps": frames_per_second * manifest.k as f64 / 1e6,
                "llrs_sha256": manifest.llrs_sha256,
                "quality_frames": counted.map(|(frames, _)| frames),
                "frame_errors": counted.map(|(_, errors)| errors),
                "settings": settings,
            })
        )
        .map_err(|error| error.to_string())
    }
}

/// Loads a bundle of `code` with at least `batch` frames. The case's decoder
/// settings are not read from it.
///
/// # Errors
///
/// As [`Workload::load`], and when the bundle holds fewer than `batch` frames.
pub fn load(bundle: &str, code: &str, batch: usize) -> Result<Workload, String> {
    let workload = Workload::load(&DecoderCase {
        bundle: bundle.to_owned(),
        code: code.to_owned(),
        iteration_cap: ITERATION_CAP,
        normalization_factor: NORMALIZATION,
        syndrome_stopping: true,
        batch_size: batch as u32,
        quality_frames: 0,
        decisions_out: None,
    })?;
    if batch > workload.manifest.frames {
        return Err(format!("the bundle holds fewer than {batch} frames"));
    }
    Ok(workload)
}

/// Indices of the frames of `decisions` (`k` bytes per frame, from frame 0)
/// with an information-bit error.
#[must_use]
pub fn erroneous_frames(workload: &Workload, decisions: &[u8]) -> Vec<usize> {
    workload
        .frame_errors(0, decisions)
        .iter()
        .enumerate()
        .filter(|(_, &errors)| errors > 0)
        .map(|(frame, _)| frame)
        .collect()
}

/// Runs `run` on the process arguments and `out`, and maps an error to a
/// failing exit status and a line on `err` with the program name.
/// `--digests <path>...` writes the SHA-256 of the executable and of each path
/// to `out` instead, and `--candidates CODE BATCH` the lines of
/// [`write_candidates`] for `candidates(CODE, BATCH)`.
pub fn main_with(
    program: &str,
    mut out: &mut dyn Write,
    err: &mut dyn Write,
    candidates: impl FnOnce(&str, usize) -> Result<Vec<Candidate>, String>,
    run: impl FnOnce(&[String], &mut dyn Write) -> Result<(), String>,
) -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        Some((flag, paths)) if flag == "--digests" => {
            experiments_common::write_executable_digests(&mut out, paths)
                .map_err(|error| error.to_string())
        }
        Some((flag, [code, batch])) if flag == "--candidates" => positive(batch, "BATCH")
            .and_then(|batch| candidates(code, batch))
            .and_then(|candidates| write_candidates(&candidates, out)),
        _ => run(&args, out),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            // The exit status reports the failure when `err` is unwritable.
            let _ = writeln!(err, "{program}: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CallTimes, FastCell, Pinning, Slices, WARM_CALLS};
    use crate::bundle::{BundleManifest, CodewordSource};

    fn args(pinning: &str) -> Vec<String> {
        ["dir", "code", "qc", "avx2", "f32", "2", "16", "3", pinning]
            .map(str::to_owned)
            .to_vec()
    }

    #[test]
    fn the_last_argument_names_the_pinning() {
        assert_eq!(
            FastCell::parse(&args("pinned")).unwrap().pinning,
            Pinning::Pinned
        );
        assert_eq!(
            FastCell::parse(&args("unpinned")).unwrap().pinning,
            Pinning::Unpinned
        );
        assert!(FastCell::parse(&args("cpu0")).is_err());
        assert!(FastCell::parse(&args("pinned")[..8]).is_err());
    }

    #[test]
    fn timed_calls_of_single_frames_cover_more_than_one() {
        let parse = |batch: &str, calls: &str| {
            let mut args = args("pinned");
            args[6] = batch.to_owned();
            args[7] = calls.to_owned();
            FastCell::parse(&args)
        };
        assert!(parse("1", "1").is_err());
        assert!(parse("2", "1").is_ok());
        let calls = parse("1", "2").unwrap().calls;
        // The smallest share a worker can have.
        let slices = Slices::new(2, 1, 1).unwrap();
        let timed: std::collections::BTreeSet<_> = (WARM_CALLS..WARM_CALLS + calls)
            .map(|call| slices.first(0, call))
            .collect();
        assert_eq!(timed.len(), 2);
    }

    #[test]
    fn no_call_is_timed_while_a_worker_warms_up() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let mut cell = FastCell::parse(&args("unpinned")).unwrap();
        cell.workers = 3;
        let warmed = AtomicUsize::new(0);
        let early = AtomicBool::new(false);
        let slices = Slices::new(128, 3, 16).unwrap();
        cell.time_calls(
            &slices,
            |index| Ok((index, 0usize)),
            |(index, calls), _| {
                if *calls < WARM_CALLS {
                    // Worker 0 warms up slowest.
                    if *index == 0 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    warmed.fetch_add(1, Ordering::SeqCst);
                } else if warmed.load(Ordering::SeqCst) < 3 * WARM_CALLS {
                    early.store(true, Ordering::SeqCst);
                }
                *calls += 1;
            },
        )
        .unwrap();
        assert!(!early.load(Ordering::SeqCst));
    }

    #[test]
    fn workers_share_no_frame_and_stay_in_the_bundle() {
        for (frames, workers, batch) in [(128, 1, 1), (128, 4, 16), (128, 4, 32), (384, 24, 16)] {
            let slices = Slices::new(frames, workers, batch).unwrap();
            let mut owner = vec![None; frames];
            for worker in 0..workers {
                for call in 0..2 * frames {
                    let first = slices.first(worker, call);
                    for frame in &mut owner[first..first + batch] {
                        assert_eq!(*frame.get_or_insert(worker), worker);
                    }
                }
            }
        }
    }

    #[test]
    fn single_frame_batches_cycle_through_a_workers_whole_share() {
        let slices = Slices::new(8, 2, 1).unwrap();
        let first = |worker| {
            (0..5)
                .map(|call| slices.first(worker, call))
                .collect::<Vec<_>>()
        };
        assert_eq!(first(0), [0, 1, 2, 3, 0]);
        assert_eq!(first(1), [4, 5, 6, 7, 4]);
    }

    #[test]
    fn a_bundle_too_small_for_the_cell_is_refused() {
        assert!(Slices::new(384, 24, 16).is_ok());
        assert!(Slices::new(383, 24, 16).is_err());
        assert!(Slices::new(8, 1, 16).is_err());
        assert!(Slices::new(4, 2, 1).is_ok());
        assert!(Slices::new(3, 2, 1).is_err(), "one frame per worker");
    }

    #[test]
    fn every_timed_call_is_kept_with_the_frames_of_its_slice() {
        let cell = FastCell::parse(&args("unpinned")).unwrap();
        let slices = Slices::new(128, 2, 16).unwrap();
        let (times, firsts) = cell
            .time_calls(&slices, |_| Ok(Vec::new()), |seen, first| seen.push(first))
            .unwrap();
        assert!(times.0.len() == 2 && times.0.iter().all(|calls| calls.len() == 3));
        for (worker, seen) in firsts.iter().enumerate() {
            let expected: Vec<_> = (0..WARM_CALLS + 3)
                .map(|call| slices.first(worker, call))
                .collect();
            assert_eq!(*seen, expected);
        }

        let times = CallTimes(vec![vec![9, 1, 5], vec![2, 8, 4], vec![7, 3, 6]]);
        assert_eq!(times.median(), 5);
        let mut line = Vec::new();
        let manifest = BundleManifest {
            schema: String::new(),
            code: String::new(),
            n: 4,
            k: 2,
            m: 2,
            nnz: 4,
            h_sha256: String::new(),
            codewords_sha256: String::new(),
            llrs_sha256: "digest".to_owned(),
            frames: 128,
            seed: 0,
            esn0_db: 0.0,
            sigma: 1.0,
            codeword_source: CodewordSource::Random,
            punctured_prefix: 0,
        };
        cell.report(
            &manifest,
            "d",
            50,
            &times,
            None,
            &serde_json::json!({}),
            &mut line,
        )
        .unwrap();
        let line: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(line["call_ns"], serde_json::json!(times.0));
        assert_eq!(line["median_call_ns"], 5);
        assert_eq!(line["llrs_sha256"], "digest");
        assert!(line["frame_errors"].is_null() && line["quality_frames"].is_null());
    }
}

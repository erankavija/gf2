//! Throughput of one decoder configuration over a recorded bundle, outside the
//! campaign lifecycle: the argument shape, pinned warm and timed call loop and
//! JSON line shared by `gf2-fast-bench` and `aff3ct-fast-bench`.

use crate::arm::DecoderCase;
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
    /// non-positive count or an unknown pinning.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let [bundle, code, kind, simd, precision, workers, batch, calls, pinning] = args else {
            return Err(
                "usage: BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS PINNING".to_owned(),
            );
        };
        Ok(Self {
            bundle: bundle.clone(),
            code: code.clone(),
            kind: kind.clone(),
            simd: simd.clone(),
            precision: precision.clone(),
            workers: positive(workers, "WORKERS")?,
            batch: positive(batch, "BATCH")?,
            calls: positive(calls, "CALLS")?,
            pinning: Pinning::parse(pinning)?,
        })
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
    /// median over workers of each worker's median call time, with the
    /// workers in index order. Timed calls start together.
    ///
    /// # Errors
    ///
    /// Returns an error when the host has fewer CPUs than pinned workers,
    /// when pinning or `init` fails, or when a worker panics.
    pub fn median_call_ns<W: Send>(
        &self,
        init: impl Fn(usize) -> Result<W, String> + Sync,
        call: impl Fn(&mut W) + Sync,
    ) -> Result<(u64, Vec<W>), String> {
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
        let (medians, workers) = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..self.workers)
                .map(|index| {
                    let (init, call, start, timed, cpus) = (&init, &call, &start, &timed, &cpus);
                    scope.spawn(move || -> Result<(u64, W), String> {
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
                                for _ in 0..WARM_CALLS {
                                    call(&mut worker);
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
                            .map(|_| {
                                let begin = Instant::now();
                                call(&mut worker);
                                begin.elapsed().as_nanos() as u64
                            })
                            .collect();
                        Ok((median_u64(nanoseconds), worker))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().map_err(|_| "a worker panicked".to_owned())?)
                .collect::<Result<(Vec<u64>, Vec<W>), String>>()
        })?;
        Ok((median_u64(medians), workers))
    }

    /// Writes the cell's JSON line to `out`. `frame_errors` counts the frames
    /// of the untimed quality pass over `quality_frames` frames that decode
    /// with an information-bit error, and `settings` holds what the decoder
    /// reports of itself.
    ///
    /// # Errors
    ///
    /// Returns an error when writing to `out` fails.
    #[allow(clippy::too_many_arguments)]
    pub fn report(
        &self,
        decoder: &str,
        iteration_cap: usize,
        k: usize,
        median_call_ns: u64,
        quality_frames: usize,
        frame_errors: usize,
        settings: &serde_json::Value,
        out: &mut dyn Write,
    ) -> Result<(), String> {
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
                "median_call_ns": median_call_ns,
                "frames_per_second": frames_per_second,
                "info_mbps": frames_per_second * k as f64 / 1e6,
                "quality_frames": quality_frames,
                "frame_errors": frame_errors,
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
    use super::{FastCell, Pinning};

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
    fn no_call_is_timed_while_a_worker_warms_up() {
        use super::WARM_CALLS;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let mut cell = FastCell::parse(&args("unpinned")).unwrap();
        cell.workers = 3;
        let warmed = AtomicUsize::new(0);
        let early = AtomicBool::new(false);
        cell.median_call_ns(
            |index| Ok((index, 0usize)),
            |(index, calls)| {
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
}

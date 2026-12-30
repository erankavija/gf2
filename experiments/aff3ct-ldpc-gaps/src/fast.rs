//! Throughput of one decoder configuration over a recorded bundle, outside the
//! campaign lifecycle: the argument shape, pinned warm and timed call loop and
//! JSON line shared by `gf2-fast-bench` and `aff3ct-fast-bench`.

use crate::arm::DecoderCase;
use crate::bundle::BundleManifest;
use crate::pool::{physical_first_cpus, pin_current_thread};
use crate::workload::{median_u64, Workload};
use std::io::{BufRead, Write};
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
/// cell decodes the same ones. The warm-up calls take a worker's first batches,
/// and its timed calls cycle through the others. A share of at most
/// [`WARM_CALLS`] batches serves both kinds of call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slices {
    /// First frames of neighbouring workers lie this far apart.
    stride: usize,
    /// Whole batches in a worker's share.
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
        let nth = if self.batches <= WARM_CALLS {
            call % self.batches
        } else if call < WARM_CALLS {
            call
        } else {
            WARM_CALLS + (call - WARM_CALLS) % (self.batches - WARM_CALLS)
        };
        worker * self.stride + nth * self.batch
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

/// `BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS PINNING`. `CALLS` is a
/// number, or `READINGSxPASSES` for that many passes of each worker over
/// `READINGS` batches of its own.
#[derive(Debug)]
pub struct FastCell {
    pub bundle: String,
    pub code: String,
    pub kind: String,
    /// `none` or a vector backend name.
    pub simd: String,
    pub precision: String,
    pub workers: usize,
    pub batch: usize,
    /// Timed calls of each worker.
    pub calls: usize,
    /// Different batches among them where `CALLS` states it. The run then times
    /// alone, on the first frames of the bundle and without their digest.
    pub readings: Option<usize>,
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
        let (calls, readings) = match calls.split_once('x') {
            Some((readings, passes)) => {
                let readings = positive(readings, "READINGS")?;
                (readings * positive(passes, "PASSES")?, Some(readings))
            }
            None => (positive(calls, "CALLS")?, None),
        };
        let cell = Self {
            bundle: bundle.clone(),
            code: code.clone(),
            kind: kind.clone(),
            simd: simd.clone(),
            precision: precision.clone(),
            workers: positive(workers, "WORKERS")?,
            batch: positive(batch, "BATCH")?,
            calls,
            readings,
            pinning: Pinning::parse(pinning)?,
        };
        if cell.batch == 1 && readings.unwrap_or(calls) == 1 {
            return Err("batch 1 needs at least 2 different timed calls".to_owned());
        }
        Ok(cell)
    }

    /// The frames a run with stated readings uses, warm-up calls included.
    #[must_use]
    pub fn stated_frames(&self) -> Option<usize> {
        let readings = self.readings?;
        Some((WARM_CALLS + readings) * self.batch * self.workers)
    }

    /// Loads the bundle of the cell, or the frames it uses of it.
    ///
    /// # Errors
    ///
    /// As [`load`] and [`Workload::load_first_unchecked`].
    pub fn load(&self) -> Result<Workload, String> {
        match self.stated_frames() {
            Some(frames) => Workload::load_first_unchecked(&self.bundle, &self.code, frames),
            None => load(&self.bundle, &self.code, self.batch),
        }
    }

    /// The frames of each call within a bundle of `frames` frames.
    ///
    /// # Errors
    ///
    /// As [`Slices::new`].
    pub fn slices(&self, frames: usize) -> Result<Slices, String> {
        let used = self.stated_frames().unwrap_or(frames);
        Slices::new(used, self.workers, self.batch)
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
    /// line keeps every timed call, by worker and in call order, and the first
    /// frame that `slices` gave it.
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
        slices: &Slices,
        counted: Option<(usize, usize)>,
        settings: &serde_json::Value,
        out: &mut dyn Write,
    ) -> Result<(), String> {
        let median_call_ns = times.median();
        let first_frames: Vec<Vec<usize>> = (0..)
            .zip(&times.0)
            .map(|(worker, calls)| {
                (0..calls.len())
                    .map(|nth| slices.first(worker, WARM_CALLS + nth))
                    .collect()
            })
            .collect();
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
                "first_frames": first_frames,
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

/// Runs `time` on the cell of `args` and its bundle. `--group BUNDLE CODE` runs
/// it on every line `KIND SIMD PRECISION WORKERS BATCH READINGSxPASSES PINNING`
/// of `input` instead and loads the bundle once. A group writes one line per
/// cell in the order of `input`; that of a failed cell holds its `failed` reason.
///
/// # Errors
///
/// Returns an error when an argument is malformed, when loading or writing
/// fails, or, outside a group, when `time` fails.
pub fn run_cells(
    args: &[String],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    time: impl Fn(&FastCell, &Workload, &mut dyn Write) -> Result<(), String>,
) -> Result<(), String> {
    let Some(("--group", group)) = args.split_first().map(|(flag, rest)| (flag.as_str(), rest))
    else {
        let cell = FastCell::parse(args)?;
        return time(&cell, &cell.load()?, out);
    };
    let [bundle, code] = group else {
        return Err("usage: --group BUNDLE CODE".to_owned());
    };
    let mut cells = Vec::new();
    let mut frames = 0;
    for line in input.lines() {
        let line = line.map_err(|error| error.to_string())?;
        let mut words = vec![bundle.clone(), code.clone()];
        words.extend(line.split_whitespace().map(str::to_owned));
        let cell = FastCell::parse(&words)?;
        let used = cell.stated_frames();
        frames = frames.max(used.ok_or("a group needs CALLS as READINGSxPASSES")?);
        cells.push(cell);
    }
    let workload = Workload::load_first_unchecked(bundle, code, frames)?;
    for cell in &cells {
        let mut line = Vec::new();
        if let Err(reason) = time(cell, &workload, &mut line) {
            line = format!("{}\n", serde_json::json!({ "failed": reason })).into_bytes();
        }
        out.write_all(&line)
            .and_then(|()| out.flush())
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Verifies every recorded digest of the bundles in `dirs` and writes the
/// digest of each one's LLRs beside its path.
fn verify(dirs: &[String], out: &mut dyn Write) -> Result<(), String> {
    for dir in dirs {
        let path = std::path::Path::new(dir);
        crate::bundle::load_manifest(path)
            .and_then(|manifest| {
                crate::bundle::verify_digests(path, &manifest)?;
                writeln!(out, "{}  {dir}", manifest.llrs_sha256)
            })
            .map_err(|error| format!("{dir}: {error}"))?;
    }
    Ok(())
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
/// to `out` instead, `--candidates CODE BATCH` the lines of
/// [`write_candidates`] for `candidates(CODE, BATCH)`, and `--verify BUNDLE...`
/// fails unless the files of every bundle have their recorded digests.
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
        Some((flag, dirs)) if flag == "--verify" => verify(dirs, out),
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
    use super::{run_cells, verify, CallTimes, FastCell, Pinning, Slices, WARM_CALLS};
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
    fn stated_readings_bound_the_frames_and_repeat_in_passes() {
        let parse = |batch: &str, calls: &str| {
            let mut args = args("pinned");
            args[6] = batch.to_owned();
            args[7] = calls.to_owned();
            FastCell::parse(&args)
        };
        let cell = parse("16", "3x2").unwrap();
        assert_eq!((cell.calls, cell.readings), (6, Some(3)));
        assert_eq!(cell.stated_frames(), Some(160));
        // A larger bundle changes no call.
        let slices = cell.slices(7296).unwrap();
        assert_eq!(slices, cell.slices(160).unwrap());
        let calls: Vec<_> = (0..WARM_CALLS + cell.calls)
            .map(|call| slices.first(1, call))
            .collect();
        assert_eq!(calls, [80, 96, 112, 128, 144, 112, 128, 144]);

        let whole = parse("16", "6").unwrap();
        assert_eq!((whole.calls, whole.stated_frames()), (6, None));
        assert_eq!(whole.slices(128), Slices::new(128, 2, 16));
        assert!(parse("1", "1x5").is_err(), "one frame for every call");
        for calls in ["0x2", "3x0", "3x", "x3", "3x2x1"] {
            assert!(parse("16", calls).is_err(), "{calls}");
        }
    }

    /// An empty directory of this process for the test `name`.
    fn bundle_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("fast-bench-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes a bundle of eight frames whose LLRs count upwards.
    fn write_bundle(dir: &std::path::Path) -> BundleManifest {
        use crate::bundle::{sha256_hex, ALIST_FILE, BUNDLE_SCHEMA, CODEWORDS_FILE};
        use crate::bundle::{LLRS_FILE, MANIFEST_FILE};
        let (n, frames) = (4, 8);
        let llrs: Vec<u8> = (0..n * frames)
            .flat_map(|value| (value as f32).to_le_bytes())
            .collect();
        let codewords = vec![0; n * frames];
        let manifest = BundleManifest {
            schema: BUNDLE_SCHEMA.to_owned(),
            code: "code".to_owned(),
            n,
            k: 2,
            m: 2,
            nnz: 4,
            h_sha256: sha256_hex(b"h"),
            codewords_sha256: sha256_hex(&codewords),
            llrs_sha256: sha256_hex(&llrs),
            frames,
            seed: 0,
            esn0_db: 0.0,
            sigma: 1.0,
            codeword_source: CodewordSource::AllZero,
            punctured_prefix: 0,
        };
        std::fs::write(dir.join(ALIST_FILE), b"h").unwrap();
        std::fs::write(dir.join(CODEWORDS_FILE), codewords).unwrap();
        std::fs::write(dir.join(LLRS_FILE), llrs).unwrap();
        let text = serde_json::to_vec(&manifest).unwrap();
        std::fs::write(dir.join(MANIFEST_FILE), text).unwrap();
        manifest
    }

    #[test]
    fn a_group_loads_the_frames_of_its_largest_cell_and_reports_every_cell() {
        let dir = bundle_dir("group");
        write_bundle(&dir);
        let path = dir.to_str().unwrap().to_owned();
        let group = |code: &str, lines: &str| {
            let args = ["--group".to_owned(), path.clone(), code.to_owned()];
            let mut out = Vec::new();
            run_cells(
                &args,
                &mut lines.as_bytes(),
                &mut out,
                |cell, bundle, out| {
                    if cell.kind == "bad" {
                        return Err("no decoder".to_owned());
                    }
                    assert_eq!(bundle.llrs, (0..24u8).map(f32::from).collect::<Vec<_>>());
                    writeln!(out, "{}", cell.kind).map_err(|e| e.to_string())
                },
            )
            .map(|()| String::from_utf8(out).unwrap())
        };
        let lines = "a none f32 1 1 2x3 pinned\nbad none f32 1 1 2x1 pinned\n\
                     b none f32 1 2 1x4 pinned\n";
        assert_eq!(
            group("code", lines).unwrap(),
            "a\n{\"failed\":\"no decoder\"}\nb\n"
        );
        assert!(group("another", lines).is_err());
        assert!(group("code", "a none f32 1 1 2 pinned\n").is_err());
        assert!(
            group("code", "a none f32 1 4 1x1 pinned\n").is_err(),
            "twelve frames of eight"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn verification_names_a_bundle_with_a_changed_file() {
        let dir = bundle_dir("verify");
        let manifest = write_bundle(&dir);
        let dirs = [dir.to_str().unwrap().to_owned()];
        let mut out = Vec::new();
        verify(&dirs, &mut out).unwrap();
        let line = String::from_utf8(out).unwrap();
        assert_eq!(line, format!("{}  {}\n", manifest.llrs_sha256, dirs[0]));
        let codewords = dir.join(crate::bundle::CODEWORDS_FILE);
        std::fs::write(codewords, [1u8; 32]).unwrap();
        let error = verify(&dirs, &mut Vec::new()).unwrap_err();
        assert!(
            error.contains(&dirs[0]) && error.contains("codewords"),
            "{error}"
        );
        std::fs::remove_dir_all(dir).unwrap();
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
    fn timed_calls_cycle_through_the_batches_no_warm_up_call_decodes() {
        let first = |slices: Slices, worker| {
            (0..6)
                .map(|call| slices.first(worker, call))
                .collect::<Vec<_>>()
        };
        let slices = Slices::new(8, 2, 1).unwrap();
        assert_eq!(first(slices, 0), [0, 1, 2, 3, 2, 3]);
        assert_eq!(first(slices, 1), [4, 5, 6, 7, 6, 7]);
        // One batch more than the warm-up calls take is the only timed one.
        let slices = Slices::new(48, 1, 16).unwrap();
        assert_eq!(first(slices, 0), [0, 16, 32, 32, 32, 32]);
        // Smaller shares have no batch to spare.
        let slices = Slices::new(64, 2, 16).unwrap();
        assert_eq!(first(slices, 1), [32, 48, 32, 48, 32, 48]);
        let slices = Slices::new(32, 2, 16).unwrap();
        assert_eq!(first(slices, 1), [16; 6]);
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

        // Shares of 64 frames hold four batches; the two warm-up calls take the
        // first two, and the third timed call returns to the third batch.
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
            &slices,
            None,
            &serde_json::json!({}),
            &mut line,
        )
        .unwrap();
        let line: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(line["call_ns"], serde_json::json!(times.0));
        assert_eq!(
            line["first_frames"],
            serde_json::json!([[32, 48, 32], [96, 112, 96], [160, 176, 160]])
        );
        assert_eq!(line["median_call_ns"], 5);
        assert_eq!(line["llrs_sha256"], "digest");
        assert!(line["frame_errors"].is_null() && line["quality_frames"].is_null());
    }
}

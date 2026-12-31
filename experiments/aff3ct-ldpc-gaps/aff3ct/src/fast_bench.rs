//! Throughput of one AFF3CT decoder configuration over a recorded bundle.
//!
//! `aff3ct-fast-bench BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS
//! PINNING` writes one JSON line to standard output through
//! [`aff3ct_ldpc_gaps::fast`], whose `run_cells` states how one process times a
//! group of cells, and `aff3ct-fast-bench --candidates CODE BATCH`
//! lists the configurations of a cell. `aff3ct-fast-bench --errors BUNDLE CODE
//! KIND SIMD PRECISION` runs the quality pass alone and names the erroneous
//! frames. [`Selection::parse`] gives the words of `KIND SIMD PRECISION`. The
//! quality pass decodes the bundle's whole native waves on one worker, so its
//! count holds for every cell and a timed run carries none.

use aff3ct_ldpc_arm::{candidates, lanes, Aff3ctWorker, Handle, Selection};
use aff3ct_ldpc_gaps::fast::{self, FastCell};
use aff3ct_ldpc_gaps::workload::Workload;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Mutex;

fn build(workload: &Workload, selection: &Selection) -> Result<Handle, String> {
    let manifest = &workload.manifest;
    Handle::build(&workload.alist(), manifest.k, manifest.n, true, selection)
}

/// Decodes the bundle's whole waves and returns their number of frames and the
/// indices of those with an information-bit error.
fn quality(workload: &Workload, prototype: &Handle) -> Result<(usize, Vec<usize>), String> {
    let wave = prototype.wave();
    let frames = workload.manifest.frames / wave * wave;
    let mut worker = Aff3ctWorker::new(prototype, frames, workload.manifest.k)?;
    worker.decode_batch(workload.frames(0, frames));
    Ok((frames, fast::erroneous_frames(workload, &worker.decisions)))
}

fn settings(selection: &Selection, prototype: &Handle) -> serde_json::Value {
    serde_json::json!({
        "specialization": prototype.specialization(),
        "wave_frames": prototype.wave(),
        "normalization_factor": selection.factor(),
        "offset": selection.offset(),
        "quantizer": selection.format.quantizer(),
    })
}

/// `--errors BUNDLE CODE KIND SIMD PRECISION`: the quality pass alone, which
/// times nothing and names each erroneous frame.
fn errors(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let [bundle, code, kind, simd, precision] = args else {
        return Err("usage: --errors BUNDLE CODE KIND SIMD PRECISION".to_owned());
    };
    let selection = Selection::parse(kind, simd, precision)?;
    selection.validate()?;
    let workload = fast::load(bundle, code, 1)?;
    let prototype = build(&workload, &selection)?;
    let (frames, erroneous) = quality(&workload, &prototype)?;
    let line = serde_json::json!({
        "code": code, "kind": kind, "simd": simd, "precision": precision,
        "llrs_sha256": workload.manifest.llrs_sha256,
        "quality_frames": frames,
        "frame_errors": erroneous.len(),
        "erroneous_frames": erroneous,
        "settings": settings(&selection, &prototype),
    });
    writeln!(out, "{line}").map_err(|error| error.to_string())
}

fn run(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if let Some(("--errors", rest)) = args.split_first().map(|(flag, rest)| (flag.as_str(), rest)) {
        return errors(rest, out);
    }
    fast::run_cells(args, &mut std::io::stdin().lock(), out, time)
}

fn time(cell: &FastCell, workload: &Workload, out: &mut dyn Write) -> Result<(), String> {
    let selection = Selection::parse(&cell.kind, &cell.simd, &cell.precision)?;
    selection.validate()?;
    let slices = cell.slices(workload.manifest.frames)?;
    let k = workload.manifest.k;
    let prototype = build(workload, &selection)?;
    let (name, settings) = (prototype.name(), settings(&selection, &prototype));

    let prototype = Mutex::new(prototype);
    let (times, _) = cell.time_calls(
        &slices,
        |_| {
            let prototype = prototype.lock().map_err(|e| e.to_string())?;
            Aff3ctWorker::new(&prototype, cell.batch, k)
        },
        |worker, first| worker.decode_batch(workload.frames(first, cell.batch)),
    )?;
    cell.report(
        &workload.manifest,
        &name,
        selection.iteration_cap as usize,
        &times,
        &slices,
        None,
        &settings,
        out,
    )
}

fn main() -> ExitCode {
    fast::main_with(
        "aff3ct-fast-bench",
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
        |code, batch| candidates(code, batch, lanes),
        run,
    )
}

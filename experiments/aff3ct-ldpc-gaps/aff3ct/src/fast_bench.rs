//! Throughput of one AFF3CT decoder configuration over a recorded bundle.
//!
//! `aff3ct-fast-bench BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS
//! PINNING` writes one JSON line to standard output through
//! [`aff3ct_ldpc_gaps::fast`], and `aff3ct-fast-bench --candidates CODE BATCH`
//! lists the configurations of a cell. [`Selection::parse`] gives the words of
//! `KIND SIMD PRECISION`. The quality pass decodes the bundle's whole native
//! waves untimed.

use aff3ct_ldpc_arm::{candidates, lanes, Aff3ctWorker, Handle, Selection};
use aff3ct_ldpc_gaps::fast::{self, FastCell};
use std::io::Write;
use std::process::ExitCode;
use std::sync::Mutex;

fn run(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let cell = FastCell::parse(args)?;
    let selection = Selection::parse(&cell.kind, &cell.simd, &cell.precision)?;
    selection.validate()?;
    let workload = cell.load()?;
    let (n, k) = (workload.manifest.n, workload.manifest.k);
    let prototype = Handle::build(&workload.alist(), k, n, true, &selection)?;
    let wave = prototype.wave();
    let name = prototype.name();
    let settings = serde_json::json!({
        "specialization": prototype.specialization(),
        "wave_frames": wave,
        "normalization_factor": selection.factor(),
        "offset": selection.offset(),
        "quantizer": selection.quantizer(),
    });

    let quality_frames = workload.manifest.frames / wave * wave;
    let mut quality = Aff3ctWorker::new(&prototype, quality_frames, k)?;
    quality.decode_batch(workload.frames(0, quality_frames));
    let frame_errors = fast::erroneous_frames(&workload, &quality.decisions);

    let llrs = workload.frames(0, cell.batch);
    let prototype = Mutex::new(prototype);
    let (median_call_ns, _) = cell.median_call_ns(
        |_| {
            let prototype = prototype.lock().map_err(|e| e.to_string())?;
            Aff3ctWorker::new(&prototype, cell.batch, k)
        },
        |worker| worker.decode_batch(llrs),
    )?;
    cell.report(
        &name,
        selection.iteration_cap as usize,
        k,
        median_call_ns,
        quality_frames,
        frame_errors,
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

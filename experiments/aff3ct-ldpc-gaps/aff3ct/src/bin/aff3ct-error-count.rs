//! Counts information-frame errors for an AFF3CT comparison configuration.

use aff3ct_ldpc_arm::{Aff3ctWorker, Handle, Selection, LINKED_AFF3CT};
use aff3ct_ldpc_gaps::bundle::{write_alist, ALIST_FILE};
use aff3ct_ldpc_gaps::error_count::{cli, run, FrameCalls, Side};
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    cli::main_with("aff3ct-error-count", Side::Aff3ct, |mut request, clock| {
        let [kind, simd, precision] = &request.settings.words;
        let selection = Selection::parse(kind, simd, precision).map_err(io::Error::other)?;
        selection.validate().map_err(io::Error::other)?;
        let source = request.source()?;
        let code = source.code();
        let (k, n) = (code.k(), code.n());
        let scratch = tempfile::tempdir()?;
        let alist = scratch.path().join(ALIST_FILE);
        write_alist(code.tanner_matrix(), &alist)?;
        let prototype = Handle::build(&alist, k, n, true, &selection).map_err(io::Error::other)?;
        let wave = prototype.wave();
        if request.settings.call_batch != wave {
            return Err(io::Error::other(format!(
                "AFF3CT requires the native batch of {wave} frames"
            )));
        }
        request.settings.observed = serde_json::json!({
            "decoder": prototype.observed().map_err(io::Error::other)?,
            "specialization": prototype.specialization(),
            "linked": LINKED_AFF3CT,
            "iteration_cap": selection.iteration_cap,
            "normalization_factor": selection.factor(),
            "offset": selection.offset(),
            "quantizer": selection.format.quantizer(),
        });
        let manifest = request.manifest()?;
        run(&request.directory, &manifest, request.point, clock, || {
            let decoder = Aff3ctWorker::new(&prototype, wave, k).map_err(io::Error::other)?;
            Ok(FrameCalls {
                source: &source,
                settings: &manifest.settings,
                decoder,
            })
        })
    })
}

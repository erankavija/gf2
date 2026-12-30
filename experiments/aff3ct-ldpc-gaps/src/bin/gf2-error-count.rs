//! Counts information-frame errors for a gf2 comparison arm.

use aff3ct_ldpc_gaps::error_count::{cli, run, Decoder, FrameCalls, Side};
use aff3ct_ldpc_gaps::gf2_route::{indexed_edges, Route, Worker};
use std::io;
use std::num::NonZeroUsize;
use std::process::ExitCode;

struct Gf2Decoder {
    worker: Box<dyn Worker>,
    workers: NonZeroUsize,
}

impl Decoder for Gf2Decoder {
    fn decode(&mut self, llrs: &[f32]) -> io::Result<(&[u8], Vec<String>)> {
        self.worker.decode(llrs, self.workers);
        let route = self.worker.last_route().map_err(io::Error::other)?;
        Ok((self.worker.decisions(), vec![route]))
    }
}

fn main() -> ExitCode {
    cli::main_with("gf2-error-count", Side::Gf2, |mut request, clock| {
        let [kind, simd, precision] = &request.settings.words;
        let route = Route::parse(kind, simd).map_err(io::Error::other)?;
        if precision != "f32" {
            return Err(io::Error::other("gf2 takes f32 inputs"));
        }
        let source = request.source()?;
        let raw = indexed_edges(source.code());
        let corpus = request.code.name();
        let code = route.code(&raw, corpus).map_err(io::Error::other)?;
        let batch = request.settings.call_batch;
        let workers = NonZeroUsize::new(request.settings.workers).expect("positive worker count");
        let build = || route.build(&code, corpus, batch).map_err(io::Error::other);
        let prototype = build()?;
        request.settings.wave = route.count_wave(batch);
        request.settings.observed = serde_json::json!({
            "algorithm": prototype.algorithm(),
            "code": route.provenance(),
            "frame_backend": prototype.frame_backend().map(|backend| format!("{backend:?}")),
            "iteration_cap": prototype.iteration_cap(),
            "is_default_configuration": route == Route::Default,
        });
        let manifest = request.manifest()?;
        let mut prototype = Some(prototype);
        run(&request.directory, &manifest, request.point, clock, || {
            let worker = match prototype.take() {
                Some(worker) => worker,
                None => build()?,
            };
            Ok(FrameCalls {
                source: &source,
                settings: &manifest.settings,
                decoder: Gf2Decoder { worker, workers },
            })
        })
    })
}

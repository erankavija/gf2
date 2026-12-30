//! Throughput of one gf2 decoder route over a recorded bundle.
//!
//! `gf2-fast-bench BUNDLE CODE KIND SIMD PRECISION WORKERS BATCH CALLS PINNING`
//! prints one JSON line through [`aff3ct_ldpc_gaps::fast`], and
//! `gf2-fast-bench --candidates CODE BATCH` lists the routes of a cell. `KIND`
//! and `SIMD` name a [`Route`]; `PRECISION` is `f32`, the precision of the input
//! LLRs. [`fast::run_cells`] states how one process times a group of cells. The
//! quality pass decodes the bundle's whole batches untimed. A run with stated
//! readings has none; `gf2-fast-bench --errors` with the same arguments makes it
//! alone, on a verified bundle and the frames of that run. After timing, `settings.workers` reports the route each worker executed for each
//! distinct wave of the batch, beside the route of the public default.

use aff3ct_ldpc_gaps::batch::{
    attach_corpus_structure, config, layered_worker, qc_worker, raw_corpus_code,
    standard_corpus_code, wave_routes, ArmPolicy, BatchRoute, BatchWorker, FrameWorker,
    LaneBackend,
};
use aff3ct_ldpc_gaps::fast::{self, Candidate, FastCell, ITERATION_CAP, NORMALIZATION};
use aff3ct_ldpc_gaps::workload::Workload;
use gf2_coding::ldpc::{DecoderConfig, LayeredDecoder, LdpcBatchDecoder, LdpcCode, QcDecoder};
use serde::Serialize;
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::ExitCode;

/// A gf2 decoder route, as `KIND SIMD` names it. Every route but
/// [`Self::Default`] states its decoder settings explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// `default auto`: the public default, `LdpcBatchDecoder::new` on the code
    /// of the standard's constructor.
    Default,
    /// `auto-route auto`: the batch decoder with the harness's flooding
    /// settings on the route production selects for them.
    Auto,
    /// `single none`: the batch decoder pinned to the single-frame route.
    Single,
    /// `lanes none|avx2`: the batch decoder pinned to the inter-frame lanes.
    Lanes(LaneBackend),
    /// `qc none|avx2`: `QcDecoder`, one frame at a time.
    Qc(LaneBackend),
    /// `layered none|avx2`: `LayeredDecoder` in i8 with the corpus code's
    /// layered configuration, one frame at a time.
    Layered(LaneBackend),
    /// `raw-layered none|avx2`: as `layered`, on the indexed AList edges
    /// alone.
    RawLayered(LaneBackend),
}

/// The code a route decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Provenance {
    StandardConstructor,
    /// AList edges with the block description attached after an exact
    /// comparison.
    AttachedStructure,
    AlistEdges,
}

impl Route {
    const ALL: [Self; 11] = [
        Self::Default,
        Self::Auto,
        Self::Single,
        Self::Lanes(LaneBackend::Portable),
        Self::Lanes(LaneBackend::Avx2),
        Self::Qc(LaneBackend::Portable),
        Self::Qc(LaneBackend::Avx2),
        Self::Layered(LaneBackend::Portable),
        Self::Layered(LaneBackend::Avx2),
        Self::RawLayered(LaneBackend::Portable),
        Self::RawLayered(LaneBackend::Avx2),
    ];

    fn words(self) -> [&'static str; 2] {
        let named = |kind, backend| match backend {
            LaneBackend::Portable => [kind, "none"],
            LaneBackend::Avx2 => [kind, "avx2"],
        };
        match self {
            Self::Default => ["default", "auto"],
            Self::Auto => ["auto-route", "auto"],
            Self::Single => ["single", "none"],
            Self::Lanes(backend) => named("lanes", backend),
            Self::Qc(backend) => named("qc", backend),
            Self::Layered(backend) => named("layered", backend),
            Self::RawLayered(backend) => named("raw-layered", backend),
        }
    }

    fn parse(kind: &str, simd: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|route| route.words() == [kind, simd])
            .ok_or_else(|| format!("no gf2 route {kind} with SIMD {simd}"))
    }

    /// The backend the route asks for, when it names one.
    fn backend(self) -> Option<LaneBackend> {
        match self {
            Self::Default | Self::Auto | Self::Single => None,
            Self::Lanes(backend)
            | Self::Qc(backend)
            | Self::Layered(backend)
            | Self::RawLayered(backend) => Some(backend),
        }
    }

    fn provenance(self) -> Provenance {
        match self {
            Self::Default => Provenance::StandardConstructor,
            Self::RawLayered(_) => Provenance::AlistEdges,
            _ => Provenance::AttachedStructure,
        }
    }

    /// The code this route decodes, from the bundle's AList code.
    fn code(self, raw: &LdpcCode, corpus: &str) -> Result<LdpcCode, String> {
        match self.provenance() {
            Provenance::StandardConstructor => standard_corpus_code(raw, corpus),
            Provenance::AttachedStructure => attach_corpus_structure(raw.clone(), corpus),
            Provenance::AlistEdges => {
                if raw.quasi_cyclic().is_some() || raw.flooding_profile().is_some() {
                    return Err("the raw code carries structure or provenance".to_owned());
                }
                Ok(raw.clone())
            }
        }
    }

    fn build(self, code: &LdpcCode, corpus: &str, batch: usize) -> Result<Box<dyn Worker>, String> {
        let decoder_config = config(NORMALIZATION, true);
        let cap = ITERATION_CAP as usize;
        let batch_worker = |decoder, config| -> Result<Box<dyn Worker>, String> {
            Ok(Box::new(Batch {
                worker: BatchWorker::from_decoder(code, batch, decoder)?,
                config,
            }))
        };
        let pinned = |route: BatchRoute| {
            batch_worker(
                route.build_decoder(code, decoder_config, cap, batch)?,
                decoder_config,
            )
        };
        let worker = match self {
            Self::Default => batch_worker(
                LdpcBatchDecoder::new(code.clone()),
                DecoderConfig::default(),
            )?,
            Self::Auto => batch_worker(
                LdpcBatchDecoder::with_config(code.clone(), decoder_config)
                    .with_max_iterations(cap),
                decoder_config,
            )?,
            Self::Single => pinned(BatchRoute::SingleFrame)?,
            Self::Lanes(backend) => pinned(BatchRoute::Lane(backend))?,
            Self::Qc(backend) => Box::new(qc_worker(
                code,
                decoder_config,
                cap,
                batch,
                backend == LaneBackend::Portable,
            )?),
            Self::Layered(backend) | Self::RawLayered(backend) => Box::new(layered_worker(
                code,
                corpus,
                batch,
                backend == LaneBackend::Portable,
            )?),
        };
        match (self.backend(), worker.frame_backend()) {
            (Some(requested), Some(running)) if requested != running => Err(format!(
                "the {self:?} decoder runs {running:?}, not {requested:?}"
            )),
            _ => Ok(worker),
        }
    }
}

/// The routes of a cell. A backend the host lacks is excluded.
fn candidates() -> Vec<Candidate> {
    let detected = LaneBackend::detected();
    Route::ALL
        .into_iter()
        .map(|route| {
            let [kind, simd] = route.words();
            let missing = route
                .backend()
                .is_some_and(|backend| backend != LaneBackend::Portable && backend != detected);
            Candidate {
                words: [kind, simd, "f32"].map(str::to_owned),
                excluded: missing.then(|| format!("the host has no {simd} kernels")),
            }
        })
        .collect()
}

/// One worker's decoder and its last batch's information-window decisions.
trait Worker: Send {
    fn decode(&mut self, llrs: &[f32], workers: NonZeroUsize);
    fn decisions(&self) -> &[u8];
    /// The check rule and its parameters.
    fn algorithm(&self) -> String;
    fn iteration_cap(&self) -> usize;
    /// The backend of a decoder that takes one frame at a time.
    fn frame_backend(&self) -> Option<LaneBackend>;
    /// The route the decoder executes for each of `waves`, the distinct waves
    /// of the last batch.
    fn executed(&mut self, waves: usize, workers: NonZeroUsize) -> Result<Vec<String>, String>;
}

struct Batch {
    worker: BatchWorker,
    config: DecoderConfig,
}

impl Worker for Batch {
    fn decode(&mut self, llrs: &[f32], workers: NonZeroUsize) {
        self.worker.decode_batch_with_workers(llrs, workers);
    }
    fn decisions(&self) -> &[u8] {
        &self.worker.decisions
    }
    fn algorithm(&self) -> String {
        format!("{:?}", self.config.algorithm())
    }
    fn iteration_cap(&self) -> usize {
        self.worker.decoder().max_iterations()
    }
    fn frame_backend(&self) -> Option<LaneBackend> {
        None
    }
    fn executed(&mut self, _: usize, workers: NonZeroUsize) -> Result<Vec<String>, String> {
        let routes = self.worker.executed_routes(workers)?;
        Ok(routes
            .iter()
            .map(|wave| format!("{:?}", wave.route))
            .collect())
    }
}

impl Worker for FrameWorker<QcDecoder> {
    fn decode(&mut self, llrs: &[f32], _: NonZeroUsize) {
        self.decode_batch(llrs);
    }
    fn decisions(&self) -> &[u8] {
        &self.decisions
    }
    fn algorithm(&self) -> String {
        format!("{:?}", config(NORMALIZATION, true).algorithm())
    }
    fn iteration_cap(&self) -> usize {
        self.cap()
    }
    fn frame_backend(&self) -> Option<LaneBackend> {
        Some(self.decoder().backend())
    }
    fn executed(&mut self, waves: usize, _: NonZeroUsize) -> Result<Vec<String>, String> {
        let route = BatchRoute::Qc(self.decoder().backend());
        Ok(vec![format!("{route:?}"); waves])
    }
}

impl Worker for FrameWorker<LayeredDecoder> {
    fn decode(&mut self, llrs: &[f32], _: NonZeroUsize) {
        self.decode_batch(llrs);
    }
    fn decisions(&self) -> &[u8] {
        &self.decisions
    }
    fn algorithm(&self) -> String {
        format!("{:?}", self.decoder().config())
    }
    fn iteration_cap(&self) -> usize {
        self.cap()
    }
    fn frame_backend(&self) -> Option<LaneBackend> {
        Some(self.decoder().backend())
    }
    fn executed(&mut self, waves: usize, _: NonZeroUsize) -> Result<Vec<String>, String> {
        Ok(vec![
            format!("Layered({:?})", self.decoder().backend());
            waves
        ])
    }
}

/// The route one distinct wave of a worker's batch executed.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct WaveReport {
    frames: usize,
    route: String,
    /// The route of `LdpcBatchDecoder::new` on the standard's code, for the
    /// same batch and worker count.
    public_default: String,
    is_default_route: bool,
}

/// Executed routes of `worker` beside those of the public `default`.
fn wave_reports(
    worker: &mut dyn Worker,
    default: &LdpcBatchDecoder,
    batch: usize,
    workers: NonZeroUsize,
) -> Result<Vec<WaveReport>, String> {
    let defaults = wave_routes(default, batch, workers);
    let executed = worker.executed(defaults.len(), workers)?;
    Ok(defaults
        .iter()
        .zip(executed)
        .map(|(wave, route)| {
            let public_default = format!("{:?}", wave.route);
            WaveReport {
                frames: wave.frames,
                is_default_route: route == public_default,
                route,
                public_default,
            }
        })
        .collect())
}

/// Decodes the whole batches of the frames that `cell` uses, and returns their
/// number of frames and how many of them have an information-bit error.
fn quality(
    cell: &FastCell,
    workload: &Workload,
    route: Route,
    code: &LdpcCode,
) -> Result<(usize, usize), String> {
    let held = workload.manifest.frames;
    let used = cell.stated_frames().unwrap_or(held);
    if used > held {
        return Err(format!(
            "the cell uses {used} frames; the bundle holds {held}"
        ));
    }
    let frames = used / cell.batch * cell.batch;
    let workers = NonZeroUsize::new(cell.workers).expect("a positive worker count");
    let mut worker = route.build(code, &cell.code, cell.batch)?;
    let mut decisions = Vec::with_capacity(frames * workload.manifest.k);
    for first in (0..frames).step_by(cell.batch) {
        worker.decode(workload.frames(first, cell.batch), workers);
        decisions.extend_from_slice(worker.decisions());
    }
    Ok((frames, fast::erroneous_frames(workload, &decisions).len()))
}

/// The quality pass of a cell alone, over the frames its timed run uses.
fn errors(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let cell = FastCell::parse(args)?;
    let route = Route::parse(&cell.kind, &cell.simd)?;
    if cell.precision != "f32" {
        return Err(format!("gf2 decodes f32, not {}", cell.precision));
    }
    let workload = fast::load(&cell.bundle, &cell.code, cell.batch)?;
    let code = route.code(&raw_corpus_code(&workload)?, &cell.code)?;
    let (frames, frame_errors) = quality(&cell, &workload, route, &code)?;
    let line = serde_json::json!({
        "code": cell.code, "kind": cell.kind, "simd": cell.simd, "precision": cell.precision,
        "workers": cell.workers, "batch": cell.batch,
        "llrs_sha256": workload.manifest.llrs_sha256,
        "quality_frames": frames,
        "frame_errors": frame_errors,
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
    let route = Route::parse(&cell.kind, &cell.simd)?;
    if cell.precision != "f32" {
        return Err(format!("gf2 decodes f32, not {}", cell.precision));
    }
    let slices = cell.slices(workload.manifest.frames)?;
    let raw = raw_corpus_code(workload)?;
    let code = route.code(&raw, &cell.code)?;
    let default = LdpcBatchDecoder::new(standard_corpus_code(&raw, &cell.code)?);
    let workers = NonZeroUsize::new(cell.workers).expect("a positive worker count");

    let counted = match cell.readings {
        None => Some(quality(cell, workload, route, &code)?),
        Some(_) => None,
    };

    let (times, mut timed) = cell.time_calls(
        &slices,
        |_| route.build(&code, &cell.code, cell.batch),
        |worker, first| worker.decode(workload.frames(first, cell.batch), workers),
    )?;
    let (algorithm, iteration_cap) = (timed[0].algorithm(), timed[0].iteration_cap());
    let reports = timed
        .iter_mut()
        .map(|worker| wave_reports(worker.as_mut(), &default, cell.batch, workers))
        .collect::<Result<Vec<_>, String>>()?;
    let settings = serde_json::json!({
        "algorithm": algorithm,
        "code": route.provenance(),
        "is_default_configuration": route == Route::Default,
        "workers": reports,
    });
    let decoder = format!("gf2-{}-{}", cell.kind, cell.simd);
    cell.report(
        &workload.manifest,
        &decoder,
        iteration_cap,
        &times,
        &slices,
        counted,
        &settings,
        out,
    )
}

fn main() -> ExitCode {
    fast::main_with(
        "gf2-fast-bench",
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
        |_, _| Ok(candidates()),
        run,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aff3ct_ldpc_gaps::batch::{corpus_layered_config, LAYERED_ITERATION_CAP};
    use aff3ct_ldpc_gaps::comparison_code::ComparisonCode;

    const CORPORA: [&str; 2] = ["dvb-t2-r12", "nr-bg1-r12"];

    /// The standard's code from its indexed edges, as a bundle's AList gives it.
    fn raw(corpus: &str) -> LdpcCode {
        let standard = ComparisonCode::parse(corpus).unwrap().build();
        let h = standard.tanner_matrix();
        let edges: Vec<_> = (0..standard.m())
            .flat_map(|row| h.row_iter(row).map(move |column| (row, column)))
            .collect();
        LdpcCode::from_edges(standard.m(), standard.n(), &edges)
    }

    fn runnable() -> impl Iterator<Item = Route> {
        Route::ALL
            .into_iter()
            .zip(candidates())
            .filter(|(_, candidate)| candidate.excluded.is_none())
            .map(|(route, _)| route)
    }

    #[test]
    fn every_route_is_listed_once_under_the_words_that_select_it() {
        for (route, candidate) in Route::ALL.into_iter().zip(candidates()) {
            let [kind, simd, precision] = &candidate.words;
            assert_eq!(Route::parse(kind, simd), Ok(route));
            assert_eq!(precision, "f32");
        }
        assert!(Route::parse("default", "avx2").is_err());
    }

    #[test]
    fn the_default_arm_is_the_public_constructor_on_the_standard_code() {
        for corpus in CORPORA {
            let raw = raw(corpus);
            let code = Route::Default.code(&raw, corpus).unwrap();
            assert!(code.flooding_profile().is_some(), "{corpus}");
            assert!(code.quasi_cyclic().is_some(), "{corpus}");
            let public = LdpcBatchDecoder::new(code.clone());
            let worker = Route::Default.build(&code, corpus, 1).unwrap();
            assert_eq!(worker.iteration_cap(), public.max_iterations());
            // The configuration `new` chose, which has no accessor.
            let config = format!("config: {:?}", DecoderConfig::default());
            assert!(format!("{public:?}").contains(&config), "{corpus}");
            assert!(config.contains(&worker.algorithm()), "{corpus}");
        }
    }

    #[test]
    fn a_differing_edge_refuses_the_standard_and_the_structured_code() {
        let raw = raw("nr-bg1-r12");
        for route in [Route::Default, Route::Auto] {
            assert!(route.code(&raw, "nr-bg1-r12").is_ok(), "{route:?}");
            assert!(route.code(&raw, "dvb-t2-r12").is_err(), "{route:?}");
        }
    }

    #[test]
    fn the_raw_layered_arm_keeps_its_settings_and_supplies_no_metadata() {
        for corpus in CORPORA {
            let raw = raw(corpus);
            let route = Route::RawLayered(LaneBackend::Portable);
            let code = route.code(&raw, corpus).unwrap();
            assert!(code.quasi_cyclic().is_none() && code.flooding_profile().is_none());
            let worker = route.build(&code, corpus, 1).unwrap();
            assert_eq!(worker.iteration_cap(), LAYERED_ITERATION_CAP);
            let settings = format!("{:?}", corpus_layered_config(corpus).unwrap());
            assert_eq!(worker.algorithm(), settings);
            let standard = ComparisonCode::parse(corpus).unwrap().build();
            assert!(route.code(&standard, corpus).is_err());
        }
    }

    /// Every arm corrects a nonzero codeword frame on every batch shape of the
    /// grid and one with a partial wave, and its route report agrees with
    /// production.
    fn every_arm_reports_its_route(corpus: &str) {
        use gf2_coding::ldpc::LdpcEncoder;
        use gf2_coding::traits::block::{BlockCode, BlockEncoder};
        use gf2_core::BitVec;
        let raw = raw(corpus);
        let standard = standard_corpus_code(&raw, corpus).unwrap();
        let encoder = LdpcEncoder::new(standard.clone()).unwrap();
        let word = encoder
            .encode(&BitVec::random_seeded(BlockCode::k(&encoder), 1))
            .unwrap();
        let frame: Vec<f32> = (0..word.len())
            .map(|i| {
                let magnitude = if i % 97 == 0 { -0.5 } else { 4.0 };
                if word.get(i) {
                    -magnitude
                } else {
                    magnitude
                }
            })
            .collect();
        let information: Vec<u8> = (0..raw.k()).map(|i| u8::from(word.get(i))).collect();
        let default = LdpcBatchDecoder::new(standard);
        for route in runnable() {
            let code = route.code(&raw, corpus).unwrap();
            for batch in [1, 8, 11, 16, 32] {
                let mut worker = route.build(&code, corpus, batch).unwrap();
                worker.decode(&frame.repeat(batch), NonZeroUsize::MIN);
                assert_eq!(
                    worker.decisions(),
                    information.repeat(batch),
                    "{corpus} {route:?} batch {batch}"
                );
                for workers in [1, 6, 24].map(|count| NonZeroUsize::new(count).unwrap()) {
                    let reports = wave_reports(worker.as_mut(), &default, batch, workers).unwrap();
                    let sizes: Vec<_> = reports.iter().map(|wave| wave.frames).collect();
                    let expected = if batch == 11 {
                        vec![8, 3]
                    } else {
                        vec![batch.min(8)]
                    };
                    assert_eq!(sizes, expected);
                    for wave in reports {
                        let executed = match route {
                            Route::Default => wave.public_default.clone(),
                            Route::Auto => wave.route.clone(),
                            Route::Single => "SingleFrame".to_owned(),
                            Route::Lanes(backend) => format!("Lane({backend:?})"),
                            Route::Qc(backend) => format!("Qc({backend:?})"),
                            Route::Layered(backend) | Route::RawLayered(backend) => {
                                format!("Layered({backend:?})")
                            }
                        };
                        assert_eq!(wave.route, executed, "{corpus} {route:?}");
                        let production = default.batch_route_with_workers(wave.frames, workers);
                        assert_eq!(wave.public_default, format!("{production:?}"));
                        assert_eq!(wave.is_default_route, wave.route == wave.public_default);
                    }
                }
            }
        }
    }

    #[test]
    fn every_dvb_t2_arm_reports_its_route_beside_the_public_default() {
        every_arm_reports_its_route("dvb-t2-r12");
    }

    #[test]
    fn every_nr_arm_reports_its_route_beside_the_public_default() {
        every_arm_reports_its_route("nr-bg1-r12");
    }
}

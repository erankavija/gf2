//! Decoder configurations shared by the gf2 timing and error-count binaries.

use crate::batch::{
    attach_corpus_structure, config, layered_worker, qc_worker, standard_corpus_code, ArmPolicy,
    BatchRoute, BatchWorker, FrameWorker, LaneBackend,
};
use crate::fast::{Candidate, ITERATION_CAP, NORMALIZATION};
use gf2_coding::ldpc::{DecoderConfig, LayeredDecoder, LdpcBatchDecoder, LdpcCode, QcDecoder};
use gf2_kernels_simd::ldpc_lanes::LANES;
use serde::Serialize;
use std::num::NonZeroUsize;

/// A gf2 decoder route, as `KIND SIMD` names it. Every route but
/// [`Self::Default`] states its decoder settings explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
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
pub enum Provenance {
    StandardConstructor,
    /// AList edges with the block description attached after an exact
    /// comparison.
    AttachedStructure,
    AlistEdges,
}

impl Route {
    pub const ALL: [Self; 11] = [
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

    pub fn words(self) -> [&'static str; 2] {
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

    pub fn parse(kind: &str, simd: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|route| route.words() == [kind, simd])
            .ok_or_else(|| format!("no gf2 route {kind} with SIMD {simd}"))
    }

    /// Reporting width fixed by the decoder interface and call shape.
    pub fn count_wave(self, batch: usize) -> usize {
        match self {
            Self::Qc(_) | Self::Layered(_) | Self::RawLayered(_) => 1,
            _ => batch.min(LANES),
        }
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

    pub fn provenance(self) -> Provenance {
        match self {
            Self::Default => Provenance::StandardConstructor,
            Self::RawLayered(_) => Provenance::AlistEdges,
            _ => Provenance::AttachedStructure,
        }
    }

    /// The code this route decodes, from the bundle's AList code.
    pub fn code(self, raw: &LdpcCode, corpus: &str) -> Result<LdpcCode, String> {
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

    pub fn build(
        self,
        code: &LdpcCode,
        corpus: &str,
        batch: usize,
    ) -> Result<Box<dyn Worker>, String> {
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

/// Builds the edge-only code used by the AList routes.
pub fn indexed_edges(standard: &LdpcCode) -> LdpcCode {
    let h = standard.tanner_matrix();
    let edges: Vec<_> = (0..standard.m())
        .flat_map(|row| h.row_iter(row).map(move |column| (row, column)))
        .collect();
    LdpcCode::from_edges(standard.m(), standard.n(), &edges)
}

/// The routes of a cell. A backend the host lacks is excluded.
pub fn candidates() -> Vec<Candidate> {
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
pub trait Worker: Send {
    fn decode(&mut self, llrs: &[f32], workers: NonZeroUsize);
    fn decisions(&self) -> &[u8];
    /// The check rule and its parameters.
    fn algorithm(&self) -> String;
    fn iteration_cap(&self) -> usize;
    /// The backend of a decoder that takes one frame at a time.
    fn frame_backend(&self) -> Option<LaneBackend>;
    /// The route observed on the last wave, with no replay.
    fn last_route(&self) -> Result<String, String>;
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
    fn last_route(&self) -> Result<String, String> {
        self.worker
            .decoder()
            .last_wave_route()
            .map(|route| format!("{route:?}"))
            .ok_or_else(|| "the batch decoder reported no executed route".to_owned())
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
    fn last_route(&self) -> Result<String, String> {
        Ok(format!("{:?}", BatchRoute::Qc(self.decoder().backend())))
    }
    fn executed(&mut self, waves: usize, _: NonZeroUsize) -> Result<Vec<String>, String> {
        Ok(vec![self.last_route()?; waves])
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
    fn last_route(&self) -> Result<String, String> {
        Ok(format!("Layered({:?})", self.decoder().backend()))
    }
    fn executed(&mut self, waves: usize, _: NonZeroUsize) -> Result<Vec<String>, String> {
        Ok(vec![self.last_route()?; waves])
    }
}

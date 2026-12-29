//! Pinned batch decoder arms with direct post-timing iteration observations.

use crate::arm::{
    self, ArmResult, ConversionCosts, DecoderCase, Normalization, NormalizationKind, Precision,
    Schedule, Stopping, StoppingKind, ARM_RESULT_SCHEMA,
};
use crate::comparison_code::ComparisonCode;
use crate::driver::{report_iterations, run_cell, CellRun, IterationSource};
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::DecoderAlgorithm;
use gf2_coding::ldpc::QcRouteBounds;
pub use gf2_coding::ldpc::{BatchRoute, LaneBackend};
use gf2_coding::ldpc::{
    DecoderConfig, LayeredConfig, LayeredDecoder, LayeredRule, LdpcBatchDecoder, LdpcCode,
    QcDecoder, QuasiCyclicLdpc,
};
use gf2_coding::llr::Llr;
use gf2_coding::traits::{BatchSoftDecoder, DecodeIntoResult};
use gf2_coding::tuning::DecodeSelectors;
use gf2_core::BitVec;
use gf2_kernels_simd::ldpc_lanes::LANES;
use std::io::Write;

/// Flooding NMS with factor `factor` and syndrome stopping when `stopping`.
#[must_use]
pub fn config(factor: f32, stopping: bool) -> DecoderConfig {
    DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(factor), stopping)
}
use crate::workload::{check_request, median_u64, Workload};
use serde::{Serialize, Serializer};
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::sync::Mutex;
use std::time::Instant;

/// Largest batch whose frame views [`BatchWorker`] keeps on the stack; it
/// covers every batch of the benchmark grids, so their timed calls do not
/// allocate.
pub const STACK_FRAMES: usize = 4 * LANES;

/// Untimed repetitions of the conversion-stage probe.
pub const STAGE_PROBES: usize = 9;

/// Worker counts in the batch arm's benchmark grid.
const ROUTE_WORKERS: [usize; 4] = [1, 6, 12, 24];

/// The selectors an arm on `route` decodes under: the conservative lane
/// bounds with the QC route closed, which give every wave the single-frame
/// route; lane bounds open to every wave size and edge count through the
/// benchmark grid's maximum of 24 workers, with the QC route closed; or the
/// conservative family, whose open QC bounds give every wave of a code with
/// retained QC structure the QC route.
#[must_use]
pub fn route_selectors(route: BatchRoute) -> DecodeSelectors {
    match route {
        BatchRoute::SingleFrame => {
            DecodeSelectors::CONSERVATIVE.with_qc_route(QcRouteBounds::CLOSED)
        }
        BatchRoute::Lane(_) => DecodeSelectors::new(1, usize::MAX, 24, 1)
            .expect("a positive group count")
            .with_qc_route(QcRouteBounds::CLOSED),
        BatchRoute::Qc(_) => DecodeSelectors::CONSERVATIVE,
    }
}

/// The route of one wave of a batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WaveRoute {
    pub frames: usize,
    #[serde(serialize_with = "debug_name")]
    pub route: BatchRoute,
}

fn debug_name<S: Serializer>(route: &BatchRoute, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{route:?}"))
}

/// The route production selects for each distinct wave of a batch of `batch`
/// frames at `workers` configured workers: the full waves, then a shorter
/// final wave.
#[must_use]
pub fn wave_routes(
    decoder: &LdpcBatchDecoder,
    batch: usize,
    workers: NonZeroUsize,
) -> Vec<WaveRoute> {
    let rest = if batch > LANES { batch % LANES } else { 0 };
    [batch.min(LANES), rest]
        .into_iter()
        .filter(|&frames| frames > 0)
        .map(|frames| WaveRoute {
            frames,
            route: decoder.batch_route_with_workers(frames, workers),
        })
        .collect()
}

/// A stage of one worker batch, in execution order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Conversion of the batch's recorded f32 values into [`Llr`].
    Pack,
    /// The batch decoder call on the batch.
    Decode,
    /// Extraction of the batch's information-window decisions.
    Extract,
}

/// Nanoseconds one worker batch spent in each [`Stage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageCosts {
    pub pack_ns: u64,
    pub decode_ns: u64,
    pub extract_ns: u64,
}

/// One worker's reused batch decoder and buffers.
pub struct BatchWorker {
    decoder: LdpcBatchDecoder,
    /// Converted LLRs of the batch.
    packed: Vec<Llr>,
    decoded: Vec<BitVec>,
    outcomes: Vec<DecodeIntoResult>,
    n: usize,
    k: usize,
    /// Information-window decisions of the last batch, `k` bytes per frame.
    pub decisions: Vec<u8>,
}

impl BatchWorker {
    /// Builds a worker decoder for a clone of `code` that decodes batches of
    /// `batch` frames on `route`.
    ///
    /// # Errors
    ///
    /// Returns an error when production selects another route for a wave,
    /// cannot confirm the route of a final partial wave, or the requested lane
    /// backend is unavailable.
    pub fn new(
        code: &LdpcCode,
        config: DecoderConfig,
        cap: usize,
        batch: usize,
        route: BatchRoute,
    ) -> Result<Self, String> {
        Self::from_decoder(code, batch, route.build_decoder(code, config, cap, batch)?)
    }

    /// Reuses a decoder built for `code` with codeword output.
    ///
    /// # Errors
    ///
    /// Returns an error when its wave granularity differs from [`LANES`].
    pub fn from_decoder(
        code: &LdpcCode,
        batch: usize,
        decoder: LdpcBatchDecoder,
    ) -> Result<Self, String> {
        let (n, k) = (code.n(), code.k());
        if decoder.batch_granularity() != LANES {
            return Err("the decoder groups frames in other waves than the arm".to_owned());
        }
        Ok(Self {
            decoder,
            packed: vec![Llr::zero(); batch * n],
            decoded: vec![BitVec::new(); batch],
            outcomes: vec![DecodeIntoResult::default(); batch],
            n,
            k,
            decisions: vec![0; batch * k],
        })
    }

    /// Decoder whose selectors and routes describe this worker.
    #[must_use]
    pub fn decoder(&self) -> &LdpcBatchDecoder {
        &self.decoder
    }

    /// Outcomes of the last batch, in frame order.
    #[must_use]
    pub fn outcomes(&self) -> &[DecodeIntoResult] {
        &self.outcomes
    }

    /// The routes each distinct wave of the worker's batch decodes on,
    /// observed by decoding the leading frames of the last batch as one wave
    /// of each size. Overwrites the outcomes and codewords of the last batch.
    ///
    /// # Errors
    ///
    /// Returns an error when a wave decodes on another route than
    /// [`wave_routes`] gives it.
    pub fn executed_routes(&mut self, workers: NonZeroUsize) -> Result<Vec<WaveRoute>, String> {
        let selected = wave_routes(&self.decoder, self.decoded.len(), workers);
        for WaveRoute { frames, route } in &selected {
            let views: Vec<&[Llr]> = self.packed.chunks_exact(self.n).take(*frames).collect();
            self.decoder.decode_batch_with_workers(
                &views,
                &mut self.decoded[..*frames],
                &mut self.outcomes[..*frames],
                workers,
            );
            let executed = self.decoder.last_wave_route();
            if executed != Some(*route) {
                return Err(format!(
                    "a wave of {frames} frames decoded on {executed:?} after selecting {route:?}"
                ));
            }
        }
        Ok(selected)
    }

    /// Bytes of the decoder's lane workspace.
    #[must_use]
    pub fn workspace_bytes(&self) -> usize {
        self.decoder.workspace_bytes()
    }

    /// Decodes every frame of `llrs`, `n` values per frame, and extracts the
    /// information-window hard decisions.
    ///
    /// The decoder receives the whole batch in one call, so it selects the
    /// route of the batch as a direct production call does. The frame views
    /// of a batch of at most [`STACK_FRAMES`] frames live on the stack, and a
    /// call on such a batch allocates nothing after the first.
    ///
    /// # Panics
    ///
    /// Panics when `llrs` holds another frame count than the worker's batch.
    pub fn decode_batch(&mut self, llrs: &[f32]) {
        self.decode_batch_with_workers(llrs, NonZeroUsize::MIN);
    }

    /// Decodes the batch with the configured concurrency of the benchmark cell.
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode_batch`] does.
    pub fn decode_batch_with_workers(&mut self, llrs: &[f32], workers: NonZeroUsize) {
        self.run_stages(llrs, workers, |_| {});
    }

    /// Decodes as [`Self::decode_batch`] and reports the time of each stage.
    ///
    /// # Panics
    ///
    /// As [`Self::decode_batch`].
    pub fn decode_batch_staged(&mut self, llrs: &[f32]) -> StageCosts {
        let mut costs = StageCosts::default();
        let mut last = Instant::now();
        self.run_stages(llrs, NonZeroUsize::MIN, |stage| {
            let now = Instant::now();
            let elapsed = now.duration_since(last).as_nanos() as u64;
            match stage {
                Stage::Pack => costs.pack_ns += elapsed,
                Stage::Decode => costs.decode_ns += elapsed,
                Stage::Extract => costs.extract_ns += elapsed,
            }
            last = now;
        });
        costs
    }

    /// Runs the batch and calls `lap` at the end of each stage.
    fn run_stages(&mut self, llrs: &[f32], workers: NonZeroUsize, mut lap: impl FnMut(Stage)) {
        let n = self.n;
        let batch = self.decoded.len();
        assert_eq!(llrs.len(), batch * n, "batch size");
        for (slot, value) in self.packed.iter_mut().zip(llrs) {
            *slot = Llr::new(*value);
        }
        lap(Stage::Pack);
        let mut stack: [&[Llr]; STACK_FRAMES] = [&[]; STACK_FRAMES];
        let heap: Vec<&[Llr]>;
        let views: &[&[Llr]] = if batch <= STACK_FRAMES {
            for (view, frame) in stack.iter_mut().zip(self.packed.chunks_exact(n)) {
                *view = frame;
            }
            &stack[..batch]
        } else {
            heap = self.packed.chunks_exact(n).collect();
            &heap
        };
        self.decoder.decode_batch_with_workers(
            black_box(views),
            &mut self.decoded,
            &mut self.outcomes,
            workers,
        );
        lap(Stage::Decode);
        for (word, decided) in self
            .decoded
            .iter()
            .zip(self.decisions.chunks_exact_mut(self.k))
        {
            for (position, bit) in decided.iter_mut().enumerate() {
                *bit = u8::from(word.get(position));
            }
        }
        black_box(&self.decisions);
        lap(Stage::Extract);
    }
}

/// A decoder that decodes one frame per call.
pub trait FrameDecoder {
    /// Decodes `llrs` with at most `cap` iterations into `codeword`.
    fn decode_frame(&mut self, llrs: &[Llr], cap: usize, codeword: &mut BitVec)
        -> DecodeIntoResult;
}

impl FrameDecoder for QcDecoder {
    fn decode_frame(
        &mut self,
        llrs: &[Llr],
        cap: usize,
        codeword: &mut BitVec,
    ) -> DecodeIntoResult {
        self.decode_codeword_into(llrs, cap, codeword)
    }
}

/// One worker's reused frame decoder and buffers, decoding a batch one frame
/// at a time with the conversion and extraction stages of [`BatchWorker`].
pub struct FrameWorker<D> {
    decoder: D,
    cap: usize,
    packed: Vec<Llr>,
    word: BitVec,
    n: usize,
    k: usize,
    /// Information-window decisions of the last batch, `k` bytes per frame.
    pub decisions: Vec<u8>,
}

impl<D: FrameDecoder> FrameWorker<D> {
    /// Wraps `decoder` of `code` for batches of `batch` frames.
    #[must_use]
    pub fn new(decoder: D, code: &LdpcCode, cap: usize, batch: usize) -> Self {
        let (n, k) = (code.n(), code.k());
        Self {
            decoder,
            cap,
            packed: vec![Llr::zero(); batch * n],
            word: BitVec::with_capacity(n),
            n,
            k,
            decisions: vec![0; batch * k],
        }
    }

    /// The wrapped decoder.
    #[must_use]
    pub fn decoder(&self) -> &D {
        &self.decoder
    }

    /// Iteration cap of every frame.
    #[must_use]
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Decodes every frame of `llrs`, `n` values per frame, and extracts the
    /// information-window hard decisions.
    ///
    /// # Panics
    ///
    /// Panics when `llrs` holds another frame count than the worker's batch.
    pub fn decode_batch(&mut self, llrs: &[f32]) {
        assert_eq!(llrs.len(), self.packed.len(), "batch size");
        for (slot, value) in self.packed.iter_mut().zip(llrs) {
            *slot = Llr::new(*value);
        }
        for (frame, decided) in self
            .packed
            .chunks_exact(self.n)
            .zip(self.decisions.chunks_exact_mut(self.k))
        {
            self.decoder
                .decode_frame(black_box(frame), self.cap, &mut self.word);
            for (position, bit) in decided.iter_mut().enumerate() {
                *bit = u8::from(self.word.get(position));
            }
        }
        black_box(&self.decisions);
    }
}

/// A [`FrameWorker`] on [`QcDecoder`], on the portable kernel when `portable`
/// is set.
///
/// # Errors
///
/// Returns an error when the code retains no QC structure the decoder accepts.
pub fn qc_worker(
    code: &LdpcCode,
    config: DecoderConfig,
    cap: usize,
    batch: usize,
    portable: bool,
) -> Result<FrameWorker<QcDecoder>, String> {
    let decoder = QcDecoder::with_config(code, config).map_err(|error| error.to_string())?;
    let decoder = if portable {
        decoder.with_portable_kernel()
    } else {
        decoder
    };
    Ok(FrameWorker::new(decoder, code, cap, batch))
}

impl FrameDecoder for LayeredDecoder {
    fn decode_frame(
        &mut self,
        llrs: &[Llr],
        cap: usize,
        codeword: &mut BitVec,
    ) -> DecodeIntoResult {
        self.decode_codeword_into(llrs, cap, codeword)
    }
}

/// Iteration cap of the layered route.
pub const LAYERED_ITERATION_CAP: usize = 25;

/// The layered configuration of the comparison code a case names.
///
/// # Errors
///
/// Returns an error for another code name.
pub fn corpus_layered_config(corpus: &str) -> Result<LayeredConfig, String> {
    match corpus {
        "dvb-t2-r12" => Ok(LayeredConfig::dvb_t2()),
        "nr-bg1-r12" => Ok(LayeredConfig::nr_5g()),
        other => Err(format!("no layered configuration for {other}")),
    }
}

/// The normalization factor of [`corpus_layered_config`].
///
/// # Errors
///
/// As [`corpus_layered_config`], and for a configuration that is not
/// normalized min-sum.
pub fn corpus_layered_factor(corpus: &str) -> Result<f32, String> {
    match corpus_layered_config(corpus)?.rule() {
        LayeredRule::Normalized { eighths } => Ok(f32::from(eighths) / 8.0),
        other => Err(format!("{corpus} decodes under {other:?}")),
    }
}

/// A [`FrameWorker`] on [`LayeredDecoder`] with the corpus code's layered
/// configuration and [`LAYERED_ITERATION_CAP`], on the portable kernel when
/// `portable` is set.
///
/// # Errors
///
/// Returns an error for a corpus without a layered configuration or when the
/// decoder refuses the code.
pub fn layered_worker(
    code: &LdpcCode,
    corpus: &str,
    batch: usize,
    portable: bool,
) -> Result<FrameWorker<LayeredDecoder>, String> {
    let config = corpus_layered_config(corpus)?;
    let decoder = LayeredDecoder::with_config(code, config).map_err(|error| error.to_string())?;
    let decoder = if portable {
        decoder.with_portable_kernel()
    } else {
        decoder
    };
    Ok(FrameWorker::new(
        decoder,
        code,
        LAYERED_ITERATION_CAP,
        batch,
    ))
}

/// The block description of the comparison code a case names: DVB-T2 R1/2
/// normal frames or NR BG1 Z=384.
///
/// # Errors
///
/// Returns an error for another code name.
pub fn corpus_structure(corpus: &str) -> Result<QuasiCyclicLdpc, String> {
    match corpus {
        "dvb-t2-r12" => Ok(LdpcCode::dvb_t2_normal(gf2_coding::CodeRate::Rate1_2)
            .quasi_cyclic()
            .expect("DVB-T2 codes retain their structure")
            .clone()),
        "nr-bg1-r12" => Ok(QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg1, 384)),
        other => Err(format!("no block description for {other}")),
    }
}

/// The bundle's code from the indexed edges of its AList alone, without block
/// description or constructor provenance.
///
/// # Errors
///
/// Returns an error when the AList is unreadable, or when the dimensions
/// differ from the manifest.
pub fn raw_corpus_code(workload: &Workload) -> Result<LdpcCode, String> {
    let code = crate::bundle::read_alist_code(&workload.alist()).map_err(|e| e.to_string())?;
    if code.n() != workload.manifest.n || code.k() != workload.manifest.k {
        return Err("the bundle dimensions differ from the built code".to_owned());
    }
    Ok(code)
}

/// The bundle's AList code with its corpus structure attached after an
/// exact parity-check comparison.
///
/// # Errors
///
/// As [`raw_corpus_code`] and [`attach_corpus_structure`].
pub fn structured_corpus_code(workload: &Workload) -> Result<LdpcCode, String> {
    attach_corpus_structure(raw_corpus_code(workload)?, &workload.manifest.code)
}

/// `code` with the block description of `corpus` attached.
///
/// # Errors
///
/// Returns an error when `corpus` has no block description, or when the
/// parity-check matrix differs from the description's lifted matrix.
pub fn attach_corpus_structure(mut code: LdpcCode, corpus: &str) -> Result<LdpcCode, String> {
    if !code.attach_quasi_cyclic(&corpus_structure(corpus)?) {
        return Err(format!(
            "the parity-check matrix of {corpus} differs from its block description"
        ));
    }
    Ok(code)
}

/// The code of `corpus` from its standard's constructor, after an exact
/// comparison of the indexed edges with `raw`.
///
/// # Errors
///
/// Returns an error for another code name, or when an edge differs.
pub fn standard_corpus_code(raw: &LdpcCode, corpus: &str) -> Result<LdpcCode, String> {
    let code = ComparisonCode::parse(corpus)?.build();
    let (standard, recorded) = (code.tanner_matrix(), raw.tanner_matrix());
    let equal = (code.m(), code.n()) == (raw.m(), raw.n())
        && (0..code.m()).all(|row| standard.row_iter(row).eq(recorded.row_iter(row)));
    if !equal {
        return Err(format!(
            "the parity-check matrix of {corpus} differs from its standard constructor"
        ));
    }
    Ok(code)
}

/// Median stage costs of [`STAGE_PROBES`] batches on a decoder with a zero
/// iteration cap.
///
/// At that cap the decoder call runs no kernel iteration: on a lane route it
/// is the transposition into the lanes, the message initialisation, the
/// terminal syndrome test and the transposition out into the decoded words,
/// and on the single-frame and QC routes that frame decoder's pass at the same
/// cap.
///
/// # Errors
///
/// Returns the construction or route-confirmation errors of
/// [`BatchWorker::new`].
pub fn probe_stages(
    code: &LdpcCode,
    config: DecoderConfig,
    batch: usize,
    route: BatchRoute,
    llrs: &[f32],
) -> Result<StageCosts, String> {
    let mut worker = BatchWorker::new(code, config, 0, batch, route)?;
    // The first call sizes the decoded words.
    worker.decode_batch(llrs);
    let probes: Vec<StageCosts> = (0..STAGE_PROBES)
        .map(|_| worker.decode_batch_staged(black_box(llrs)))
        .collect();
    let median = |stage: fn(&StageCosts) -> u64| median_u64(probes.iter().map(stage).collect());
    Ok(StageCosts {
        pack_ns: median(|costs| costs.pack_ns),
        decode_ns: median(|costs| costs.decode_ns),
        extract_ns: median(|costs| costs.extract_ns),
    })
}

/// Untimed diagnostics an arm writes to its diagnostics stream, which the
/// arm binary sends to standard error and the runner journals as a child
/// diagnostic.
#[derive(Debug, Serialize)]
struct Diagnostics<'a> {
    kind: &'static str,
    arm: &'a str,
    /// The route of every wave, as the decoder reports it.
    route: String,
    lane_min_frames: usize,
    lane_max_edges: usize,
    lane_max_workers: usize,
    granules_per_task: usize,
    batch_frames: usize,
    wave_frames: usize,
    /// Lane workspace bytes each worker's decoder reports, in worker order.
    workspace_bytes: Vec<usize>,
    /// Probes behind each of `pack_ns`, `batch_fill_ns` and `unpack_ns`.
    stage_probes: usize,
    stage_statistic: &'static str,
    /// `batch_fill_ns` is the decoder call of [`probe_stages`].
    conversion: ConversionCosts,
}

/// Decoder construction and route diagnostics for the shared cell lifecycle.
pub trait ArmPolicy: Sync {
    /// Per-worker route observations, collected before dispatch.
    type Observation: Send;

    /// Prepares the corpus code named `corpus` once, outside timing.
    ///
    /// # Errors
    ///
    /// Returns an error when the arm cannot run on the code.
    fn prepare_code(&self, code: LdpcCode, _corpus: &str) -> Result<LdpcCode, String> {
        Ok(code)
    }

    /// Builds this arm's codeword decoder.
    ///
    /// # Errors
    ///
    /// Returns an error when this arm cannot build its decoder for the code or
    /// request. A policy with a pinned route also errors when production
    /// selects another route or cannot confirm the pinned route for every wave.
    fn build_decoder(
        &self,
        code: &LdpcCode,
        config: DecoderConfig,
        cap: usize,
        batch: usize,
    ) -> Result<LdpcBatchDecoder, String>;

    /// Observes the routes with the cell's actual worker count.
    fn observe(
        &self,
        decoder: &LdpcBatchDecoder,
        batch: usize,
        workers: NonZeroUsize,
    ) -> Self::Observation;

    /// Writes untimed diagnostics to `diagnostics` and returns the result's
    /// selected path.
    ///
    /// # Errors
    ///
    /// Returns an error when a diagnostic probe, serialization or write fails.
    fn report(
        &self,
        context: CellContext<'_>,
        observations: Vec<Self::Observation>,
        workspace_bytes: Vec<usize>,
        cell: &mut CellRun,
        diagnostics: &mut dyn Write,
    ) -> Result<String, String>;
}

/// Inputs available to an arm's untimed diagnostic probes.
pub struct CellContext<'a> {
    pub arm_name: &'a str,
    pub code: &'a LdpcCode,
    pub decoder_config: DecoderConfig,
    pub batch: usize,
    pub llrs: &'a [f32],
    /// The route of each worker's last decoded wave, in worker order.
    pub executed_routes: &'a [Option<BatchRoute>],
}

impl ArmPolicy for BatchRoute {
    type Observation = ();

    fn build_decoder(
        &self,
        code: &LdpcCode,
        config: DecoderConfig,
        cap: usize,
        batch: usize,
    ) -> Result<LdpcBatchDecoder, String> {
        let route = *self;
        let decoder =
            LdpcBatchDecoder::with_selectors(code.clone(), config, route_selectors(route))
                .with_max_iterations(cap);
        let decoder = match route {
            BatchRoute::Lane(LaneBackend::Portable) | BatchRoute::Qc(LaneBackend::Portable) => {
                decoder.with_portable_lanes()
            }
            _ => decoder,
        };
        let final_wave_frames = if batch > LANES { batch % LANES } else { 0 };
        for worker_count in ROUTE_WORKERS {
            let workers = NonZeroUsize::new(worker_count).expect("positive benchmark worker count");
            // The route of the total batch is the route of each full wave.
            let observed = decoder.batch_route_with_workers(batch, workers);
            if batch > 0 && observed != route {
                return Err(format!(
                    "a whole-batch wave of {} frames in a {batch}-frame batch takes {observed:?} with {worker_count} workers; the arm declares {route:?}",
                    batch.min(LANES),
                ));
            }
            if final_wave_frames > 0 {
                // A final partial wave takes the route of its own size.
                let partial = decoder.batch_route_with_workers(final_wave_frames, workers);
                if partial != route {
                    return Err(format!(
                        "the final partial wave of {final_wave_frames} frames in a {batch}-frame batch takes {partial:?} with {worker_count} workers; the arm declares {route:?}"
                    ));
                }
            }
        }
        Ok(decoder)
    }

    fn observe(&self, _: &LdpcBatchDecoder, _: usize, _: NonZeroUsize) {}

    fn report(
        &self,
        context: CellContext<'_>,
        _: Vec<()>,
        workspace_bytes: Vec<usize>,
        cell: &mut CellRun,
        diagnostics: &mut dyn Write,
    ) -> Result<String, String> {
        let route = *self;
        let CellContext {
            arm_name,
            code,
            decoder_config,
            batch,
            llrs,
            ..
        } = context;
        let stages = probe_stages(code, decoder_config, batch, route, llrs)?;
        cell.conversion.pack_ns = stages.pack_ns;
        cell.conversion.batch_fill_ns = stages.decode_ns;
        cell.conversion.unpack_ns = stages.extract_ns;

        let selectors = route_selectors(route);
        let record = Diagnostics {
            kind: "batch-decoder-diagnostics",
            arm: arm_name,
            route: format!("{route:?}"),
            lane_min_frames: selectors.lane_min_frames(),
            lane_max_edges: selectors.lane_max_edges(),
            lane_max_workers: selectors.lane_max_workers().get(),
            granules_per_task: selectors.granules_per_task().get(),
            batch_frames: batch,
            wave_frames: LANES,
            workspace_bytes: workspace_bytes.clone(),
            stage_probes: STAGE_PROBES,
            stage_statistic: "median",
            conversion: cell.conversion,
        };
        writeln!(
            diagnostics,
            "{}",
            serde_json::to_string(&record).map_err(|e| e.to_string())?
        )
        .map_err(|e| e.to_string())?;

        Ok(format!(
            "gf2-coding LdpcBatchDecoder f32 flooding normalized min-sum, route {route:?} under \
             selectors lane_min_frames {} lane_max_edges {}, batches of {batch} frames in waves \
             of {LANES}, lane workspace {} bytes per worker, reused decoder per worker; \
             {} pinned workers, {} process threads",
            selectors.lane_min_frames(),
            selectors.lane_max_edges(),
            workspace_bytes.first().copied().unwrap_or_default(),
            cell.workers_observed,
            cell.threads.ready
        ))
    }
}

/// Runs one steady-state cell of the batch decoder on `route`, writes the arm
/// result to `out` and untimed diagnostic lines to `diagnostics`.
///
/// # Errors
///
/// Returns an error when the request, the bundle or the prepared quality is
/// unusable, when a wave leaves `route`, or when a worker violates its
/// placement or decodes other than the prepared per-frame error counts.
pub fn run(
    arm_name: &str,
    route: BatchRoute,
    out: &mut dyn Write,
    diagnostics: &mut dyn Write,
) -> Result<(), String> {
    run_with_policy(arm_name, route, out, diagnostics)
}

/// Runs the shared cell lifecycle with arm-specific construction and diagnostics.
///
/// # Errors
///
/// As [`run`], including errors from `policy`.
pub fn run_with_policy(
    arm_name: &str,
    policy: impl ArmPolicy,
    out: &mut dyn Write,
    diagnostics: &mut dyn Write,
) -> Result<(), String> {
    let request = arm::read_request()?;
    let quality = arm::prepared_quality()?
        .ok_or("steady-state cells reuse prepared quality; GF2_LDPC_QUALITY is unset")?;
    let case: DecoderCase = serde_json::from_value(request.case.clone())
        .map_err(|error| format!("case does not decode: {error}"))?;
    let workload = Workload::load(&case)?;
    check_request(&request, &case, workload.manifest.frames)?;
    // The settings of the single-frame decode that produced the prepared
    // record: each frame of a batch equals that decode bit for bit.
    let settings = arm::ArmSettings {
        precision: Precision::F32,
        schedule: Schedule::Flooding,
        normalization: Normalization {
            kind: NormalizationKind::NormalizedMinSum,
            factor: Some(f64::from(case.normalization_factor)),
        },
        iteration_cap: case.iteration_cap,
        stopping: Stopping {
            kind: if case.syndrome_stopping {
                StoppingKind::Syndrome
            } else {
                StoppingKind::Fixed
            },
            crc: None,
        },
        batch_size: 1,
    };
    if quality.settings != settings {
        return Err("the prepared quality was produced under other settings".to_owned());
    }
    let batch = case.batch_size as usize;
    let llrs = workload.frames(0, batch);

    let setup_start = Instant::now();
    let code = crate::bundle::read_alist_code(&workload.alist()).map_err(|e| e.to_string())?;
    if code.n() != workload.manifest.n
        || code.k() != workload.manifest.k
        || code.tanner_matrix().nnz() != workload.manifest.nnz
    {
        return Err("the bundle dimensions differ from the built code".to_owned());
    }
    let code = policy.prepare_code(code, &case.code)?;
    let decoder_config = config(case.normalization_factor, case.syndrome_stopping);
    let cap = case.iteration_cap as usize;
    let concurrency = NonZeroUsize::new(request.cpus.len());
    let observations = Mutex::new(
        std::iter::repeat_with(|| None)
            .take(request.cpus.len())
            .collect::<Vec<_>>(),
    );
    let mut executed_routes = vec![None; request.cpus.len()];
    let mut cell = run_cell(
        arm_name,
        &request,
        &workload,
        &quality,
        diagnostics,
        setup_start,
        0,
        |worker| {
            let decoder = policy.build_decoder(&code, decoder_config, cap, batch)?;
            let state = BatchWorker::from_decoder(&code, batch, decoder)?;
            let observed =
                policy.observe(state.decoder(), batch, concurrency.expect("nonempty pool"));
            observations.lock().expect("worker observations")[worker] =
                Some((state.workspace_bytes(), observed));
            Ok(state)
        },
        |worker: &mut BatchWorker| {
            worker.decode_batch_with_workers(llrs, concurrency.expect("nonempty pool"))
        },
        |worker: &BatchWorker| &worker.decisions,
        |index, worker, diagnostics| {
            let iterations: Vec<u32> = worker
                .outcomes
                .iter()
                .map(|outcome| outcome.iterations as u32)
                .collect();
            report_iterations(
                arm_name,
                index,
                IterationSource::Direct,
                &iterations,
                diagnostics,
            )?;
            executed_routes[index] = worker.decoder().last_wave_route();
            Ok(())
        },
    )?;
    let observations = observations.into_inner().expect("worker observations");
    let (workspace_bytes, routes) = observations.into_iter().map(Option::unwrap).unzip();
    let selected_path = policy.report(
        CellContext {
            arm_name,
            code: &code,
            decoder_config,
            batch,
            llrs,
            executed_routes: &executed_routes,
        },
        routes,
        workspace_bytes,
        &mut cell,
        diagnostics,
    )?;

    let result = ArmResult {
        schema: ARM_RESULT_SCHEMA.to_owned(),
        windows: cell.windows,
        calibrated: Some(true),
        cache_state_applied: request.cache_state,
        workers_observed: cell.workers_observed,
        cpus_observed: arm::observed_cpus(),
        selected_path: Some(selected_path),
        conversion: Some(cell.conversion),
        quality: Some(quality),
    };
    arm::write_result(&result, out)
}

#[cfg(test)]
mod tests {
    use super::{
        corpus_structure, layered_worker, probe_stages, qc_worker, BatchWorker, NonZeroUsize,
        LANES, ROUTE_WORKERS,
    };
    use crate::reference::{config, Gf2Worker};
    use gf2_coding::ldpc::nr_5g::NrBaseGraph;
    use gf2_coding::ldpc::{BatchRoute, LaneBackend, LdpcCode, LdpcEncoder, QuasiCyclicLdpc};
    use gf2_coding::traits::block::BlockEncoder;
    use gf2_core::BitVec;

    const CAP: usize = 12;

    fn code() -> LdpcCode {
        let base = vec![
            vec![0, 3, 7, 1, 0, -1],
            vec![5, 0, 11, -1, 2, 9],
            vec![9, 13, 0, 6, -1, 4],
        ];
        LdpcCode::from_quasi_cyclic(&QuasiCyclicLdpc::new(base, 16))
    }

    fn attached_nr_bg1_z384() -> LdpcCode {
        LdpcCode::nr_5g(NrBaseGraph::Bg1, 384)
    }

    /// Recorded-style f32 LLRs of `frames` noisy codewords; the noise grows
    /// with the frame index so a batch mixes converging and failing frames.
    fn recorded(code: &LdpcCode, frames: usize) -> Vec<f32> {
        let encoder = LdpcEncoder::new(code.clone()).unwrap();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut llrs = Vec::with_capacity(frames * code.n());
        for frame in 0..frames {
            let codeword = encoder
                .encode(&BitVec::random_seeded(
                    gf2_coding::traits::block::BlockCode::k(&encoder),
                    frame as u64,
                ))
                .unwrap();
            let spread = 1.0 + frame as f32 * 0.6;
            for position in 0..codeword.len() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let unit = (state >> 40) as f32 / (1u64 << 24) as f32;
                let sign = if codeword.get(position) { -1.0 } else { 1.0 };
                llrs.push(sign * 2.0 + (unit - 0.5) * 2.0 * spread);
            }
        }
        llrs
    }

    fn routes() -> Vec<BatchRoute> {
        vec![
            BatchRoute::SingleFrame,
            BatchRoute::Lane(LaneBackend::Portable),
            BatchRoute::Lane(LaneBackend::detected()),
        ]
    }

    #[test]
    fn each_route_decodes_the_single_frame_decisions() {
        let code = code();
        let decoder_config = config(0.75, true);
        for batch in [1, LANES - 1, LANES, LANES + 1, 2 * LANES + 1] {
            let llrs = recorded(&code, batch);
            let mut reference = Gf2Worker::new(&code, decoder_config, batch, CAP);
            reference.decode_batch(&llrs);
            for route in routes() {
                let mut worker =
                    BatchWorker::new(&code, decoder_config, CAP, batch, route).expect("route");
                for workers in ROUTE_WORKERS {
                    worker.decode_batch_with_workers(&llrs, NonZeroUsize::new(workers).unwrap());
                    assert_eq!(
                        worker.decisions, reference.decisions,
                        "{route:?} batch {batch} workers {workers}"
                    );
                }
                assert_eq!(
                    worker.decisions, reference.decisions,
                    "{route:?} batch {batch}"
                );
                worker.decode_batch_staged(&llrs);
                assert_eq!(
                    worker.decisions, reference.decisions,
                    "{route:?} batch {batch}"
                );
            }
        }
    }

    #[test]
    fn the_qc_frame_worker_decodes_the_single_frame_decisions() {
        let code = code();
        let decoder_config = config(0.75, true);
        for batch in [1, LANES + 1] {
            let llrs = recorded(&code, batch);
            let mut reference = Gf2Worker::new(&code, decoder_config, batch, CAP);
            reference.decode_batch(&llrs);
            for portable in [true, false] {
                let mut worker =
                    qc_worker(&code, decoder_config, CAP, batch, portable).expect("QC");
                worker.decode_batch(&llrs);
                worker.decode_batch(&llrs);
                assert_eq!(worker.decisions, reference.decisions, "batch {batch}");
            }
        }
        let plain = LdpcCode::from_edges(3, 6, &[(0, 0), (1, 1), (2, 2)]);
        assert!(qc_worker(&plain, decoder_config, CAP, 1, true).is_err());
    }

    #[test]
    fn the_layered_worker_decodes_a_clean_corpus_frame() {
        let code = attached_nr_bg1_z384();
        for portable in [true, false] {
            let mut worker = layered_worker(&code, "nr-bg1-r12", 2, portable).expect("layered");
            worker.decode_batch(&vec![4.0; 2 * code.n()]);
            assert!(worker.decisions.iter().all(|&bit| bit == 0));
        }
        assert!(layered_worker(&code, "other", 1, true).is_err());
    }

    #[test]
    fn corpus_structures_lift_to_the_corpus_codes() {
        let dvb = LdpcCode::dvb_t2_normal(gf2_coding::CodeRate::Rate1_2);
        let h = dvb.tanner_matrix();
        let edges: Vec<_> = (0..dvb.m())
            .flat_map(|row| h.row_iter(row).map(move |col| (row, col)))
            .collect();
        let mut plain = LdpcCode::from_edges(dvb.m(), dvb.n(), &edges);
        assert!(plain.attach_quasi_cyclic(&corpus_structure("dvb-t2-r12").unwrap()));
        let mut nr = attached_nr_bg1_z384();
        assert!(nr.attach_quasi_cyclic(&corpus_structure("nr-bg1-r12").unwrap()));
        assert!(!plain.attach_quasi_cyclic(&corpus_structure("nr-bg1-r12").unwrap()));
        assert!(corpus_structure("other").is_err());
    }

    #[test]
    fn an_arm_refuses_a_wave_on_another_route() {
        let code = code();
        let absent = match LaneBackend::detected() {
            LaneBackend::Portable => LaneBackend::Avx2,
            LaneBackend::Avx2 => return,
        };
        let refused = BatchWorker::new(
            &code,
            config(0.75, true),
            CAP,
            LANES,
            BatchRoute::Lane(absent),
        );
        assert!(refused.err().expect("refused").contains("the arm declares"));
    }

    #[test]
    fn forced_qc_holds_every_wave_of_attached_nr_bg1_z384() {
        let code = attached_nr_bg1_z384();
        let route = BatchRoute::Qc(LaneBackend::Portable);
        for batch in [1, LANES, 2 * LANES + 3] {
            let worker = BatchWorker::new(&code, config(0.75, true), CAP, batch, route)
                .expect("frozen QC route");
            for worker_count in ROUTE_WORKERS {
                assert_eq!(
                    worker
                        .decoder()
                        .batch_route_with_workers(batch, NonZeroUsize::new(worker_count).unwrap()),
                    route,
                    "{batch} frames, {worker_count} workers"
                );
            }
        }

        let unattached = code.without_quasi_cyclic();
        let refused = BatchWorker::new(&unattached, config(0.75, true), CAP, 1, route)
            .err()
            .expect("a code without QC structure takes no QC wave");
        assert!(refused.contains("SingleFrame"), "{refused}");
    }

    #[test]
    fn the_stage_probe_decodes_the_channel_hard_decisions() {
        let code = code();
        let batch = LANES + 3;
        let llrs = recorded(&code, batch);
        for route in routes() {
            let mut worker =
                BatchWorker::new(&code, config(0.75, true), 0, batch, route).expect("route");
            worker.decode_batch(&llrs);
            for (frame, decided) in worker.decisions.chunks_exact(code.k()).enumerate() {
                let channel = &llrs[frame * code.n()..][..code.k()];
                let expected: Vec<u8> = channel.iter().map(|llr| u8::from(*llr < 0.0)).collect();
                assert_eq!(decided, expected, "{route:?} frame {frame}");
            }
            probe_stages(&code, config(0.75, true), batch, route, &llrs).expect("probe");
        }
    }

    #[test]
    fn selectors_route_every_wave_size_to_the_declared_route() {
        let code = code();
        for route in routes() {
            let worker =
                BatchWorker::new(&code, config(0.75, true), CAP, LANES, route).expect("route");
            for frames in 1..=LANES {
                for workers in ROUTE_WORKERS {
                    assert_eq!(
                        worker
                            .decoder
                            .batch_route_with_workers(frames, NonZeroUsize::new(workers).unwrap()),
                        route,
                        "{frames} frames, {workers} workers"
                    );
                }
            }
        }
    }
}

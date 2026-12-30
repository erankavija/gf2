//! Monte Carlo BER/BLER simulation over a [`ChannelModel`]: uncoded sweeps and
//! coded sweeps for [`SoftDecoder`], [`IterativeSoftDecoder`] and closure
//! decoders, run through [`SimulationRunner`], with CSV/JSON export through
//! [`SimulationResults`].

use crate::channel::AwgnChannel;
#[cfg(feature = "sim-observability")]
use crate::checkpoint::{ConfigHash, HashAlgorithm};
use crate::llr::Llr;
use crate::modem::{
    AnalysisCapture, BatchMapper, BatchSoftDemapper, DemapInput, DemapMethod, ModemSpec,
    ReferenceMapper, ReferenceSoftDemapper,
};
use crate::traits::block::{BinaryBlockCode, BlockEncoder};
use crate::traits::{DecoderResult, IterativeSoftDecoder, SoftDecoder};
use crate::{EbN0Db, EsN0Db};
use gf2_core::BitVec;
use rand::Rng;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(feature = "sim-observability")]
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;

pub mod campaign;
mod identity;
mod point_stream;
mod resume;
pub use identity::{IdentityPart, LinkIdentity, ParseIdentityError};
pub use point_stream::{PointId, PointStream, StreamKey, StreamScheme};
pub use resume::SimulationError;

/// Serializes every JSONL append (progress and `point_complete`) across
/// parallel simulation workers.
static JSONL_WRITE_LOCK: Mutex<()> = Mutex::new(());
use std::time::{Duration, Instant};

#[cfg(feature = "sim-observability")]
fn is_interrupted(config: &SimulationConfig) -> bool {
    config.interrupt.load(Ordering::SeqCst)
}

#[cfg(feature = "sim-observability")]
fn check_interrupt(config: &SimulationConfig) -> Result<(), SimulationError> {
    if is_interrupted(config) {
        return Err(SimulationError::Interrupted);
    }
    Ok(())
}

/// Per-SNR-point checkpoint stored at `<checkpoint_dir>/snr_<index>.json`.
#[cfg(feature = "sim-observability")]
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SnrCheckpoint {
    snr_index: usize,
    /// For readers of the file; `config_hash` identifies the point, and JSON
    /// stores a non-finite value as null.
    #[serde(skip_deserializing)]
    eb_n0_db: Option<EbN0Db>,
    frames_completed: usize,
    errors_accumulated: usize,
    total_iterations: usize,
    // Explicit null means no count. A missing field leaves the query units unknown.
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    decoder_queries: Option<usize>,
    total_bits: usize,
    total_bit_errors: usize,
    frames_target: usize,
    errors_target: usize,
    /// `true` means the point hit `frames_target` or `errors_target`; resume
    /// skips it. `false` means a heartbeat snapshot mid-point: the point
    /// continues at frame `frames_completed`, on that frame's own stream.
    completed: bool,
    /// `"blake3:<64 hex chars>"` — BLAKE3 of the canonical config encoding.
    config_hash: ConfigHash,
    /// What the frames were simulated with. `config_hash` covers it, and the
    /// readable form lets a refusal name the difference.
    #[serde(default)]
    link: Option<LinkIdentity>,
}

#[cfg(feature = "sim-observability")]
impl SnrCheckpoint {
    fn result(&self, eb_n0_db: EbN0Db) -> SimulationResult {
        SimulationResult::from_coded_counts(
            eb_n0_db,
            self.total_bits,
            self.total_bit_errors,
            self.frames_completed,
            self.errors_accumulated,
            self.total_iterations,
            self.decoder_queries,
        )
    }
}

/// BLAKE3 hash, as `"blake3:<64 lowercase hex chars>"`, over the random-stream
/// scheme, the SNR points in order, `min_errors`, `max_frames`,
/// `max_decoder_iterations`, the base seed and the text of
/// [`SimulationConfig::link`].
///
/// The code, the channel and the decoder enter only as `link` describes them.
/// Output and observability paths, the heartbeat cadence and the interrupt
/// token are excluded, so changing them keeps a checkpoint directory valid.
#[cfg(feature = "sim-observability")]
fn compute_config_hash(config: &SimulationConfig, seed: u64) -> ConfigHash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&point_stream::STREAM_SCHEME.to_bytes());
    hasher.update(&(config.eb_n0_points_db.len() as u64).to_le_bytes());
    for &db in &config.eb_n0_points_db {
        hasher.update(&PointId::from(db).to_bits().to_le_bytes());
    }
    hasher.update(&(config.min_errors as u64).to_le_bytes());
    hasher.update(&(config.max_frames as u64).to_le_bytes());
    hasher.update(&(config.max_decoder_iterations as u64).to_le_bytes());
    hasher.update(&seed.to_le_bytes());
    if let Some(link) = config.recorded_link() {
        hasher.update(b"link:");
        hasher.update(link.to_string().as_bytes());
    }
    ConfigHash::new(HashAlgorithm::Blake3, *hasher.finalize().as_bytes())
}

#[cfg(feature = "sim-observability")]
fn checkpoint_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("snr_{:04}.json", index))
}

#[cfg(feature = "sim-observability")]
fn config_hash_path(dir: &Path) -> PathBuf {
    dir.join("config_hash.txt")
}

/// Writes to a `.tmp` file then renames, so an interrupt leaves no torn checkpoint.
#[cfg(feature = "sim-observability")]
fn write_checkpoint_atomic(path: &Path, ckpt: &SnrCheckpoint) -> Result<(), SimulationError> {
    let tmp = path.with_extension("tmp");
    serde_json::to_string_pretty(ckpt)
        .map_err(std::io::Error::from)
        .and_then(|contents| std::fs::write(&tmp, contents))
        .map_err(resume::io_at(&tmp))?;
    std::fs::rename(&tmp, path).map_err(resume::io_at(path))
}

#[cfg(feature = "sim-observability")]
fn save_completed_point(
    config: &SimulationConfig,
    config_hash: &ConfigHash,
    idx: usize,
    result: &SimulationResult,
) -> Result<(), SimulationError> {
    if let Some(ref ckpt_dir) = config.checkpoint_dir {
        let ckpt = SnrCheckpoint {
            snr_index: idx,
            eb_n0_db: Some(result.eb_n0_db),
            frames_completed: result.num_frames,
            errors_accumulated: result.num_frame_errors,
            total_iterations: result
                .avg_iterations
                .map(|a| (a * result.num_frames as f64).round() as usize)
                .unwrap_or(0),
            decoder_queries: result
                .avg_queries_per_bit
                .map(|q| (q * result.num_bits as f64).round() as usize),
            total_bits: result.num_bits,
            total_bit_errors: result.num_bit_errors,
            frames_target: config.max_frames,
            errors_target: config.min_errors,
            completed: true,
            config_hash: *config_hash,
            link: config.recorded_link(),
        };
        write_checkpoint_atomic(&checkpoint_path(ckpt_dir, idx), &ckpt)?;
    }
    Ok(())
}

#[cfg(feature = "sim-observability")]
fn start_campaign(config_hash: &ConfigHash, seed: u64) -> tracing::span::EnteredSpan {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_nanos());
    let run_uuid = format!("{:032x}", now ^ u128::from(seed));
    let guard = tracing::info_span!("campaign", %config_hash, run_uuid, seed).entered();
    tracing::info!(name: "campaign_start", event_type = "campaign_start", %config_hash, run_uuid, seed);
    guard
}

/// Installs a JSON-lines tracing subscriber appending to
/// `config.tracing_log_path` as the thread-local default and returns the guard
/// that restores the previous subscriber. Returns `None` when no path is set
/// or the file cannot be opened.
///
/// The subscriber is thread-local: rayon workers re-enter it through a cloned
/// `Dispatch`.
#[cfg(feature = "sim-observability")]
fn setup_tracing_guard(config: &SimulationConfig) -> Option<tracing::subscriber::DefaultGuard> {
    use tracing_subscriber::{fmt, prelude::*, registry};

    let path = config.tracing_log_path.as_ref()?;

    // Keep one extra dispatcher registered for the lifetime of the process.
    // With at most one registered dispatcher, tracing-core (0.1.36) computes a
    // callsite's cached `Interest` on its first hit from the hitting thread's
    // current dispatch, so a thread without a subscriber can cache
    // `Interest::never` for a shared callsite and drop that event for every
    // other thread. A second, no-op dispatcher makes interest computation fold
    // over the registered list (`never.and(always) == sometimes`).
    static ANTI_JUSTONE_DISPATCH: std::sync::OnceLock<tracing::Dispatch> =
        std::sync::OnceLock::new();
    ANTI_JUSTONE_DISPATCH
        .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "cannot open tracing log; tracing disabled");
            return None;
        }
    };

    let layer = fmt::layer()
        .json()
        .with_writer(Mutex::new(file))
        .with_span_list(false)
        .with_current_span(true);
    let subscriber = registry().with(layer);
    Some(subscriber.set_default())
}

/// Opens the `snr_point` span of one SNR point. `es_n0_db` is the channel's
/// own Es/N0 and the span omits that field for `None`.
#[cfg(feature = "sim-observability")]
fn snr_point_span(
    eb_n0_db: EbN0Db,
    es_n0_db: Option<EsN0Db>,
    config: &SimulationConfig,
) -> tracing::Span {
    let span = tracing::info_span!(
        "snr_point",
        eb_n0_db = eb_n0_db.0,
        es_n0_db = tracing::field::Empty,
        frames_target = config.max_frames,
        errors_target = config.min_errors,
    );
    if let Some(es_n0_db) = es_n0_db {
        span.record("es_n0_db", es_n0_db.0);
    }
    span
}

type StoredRows = HashMap<PointId<EbN0Db>, SimulationResult>;

const CSV_HEADER: &str =
    "eb_n0_db,ber,bler,num_bits,num_bit_errors,num_frames,num_frame_errors,avg_iterations_per_frame,avg_queries_per_bit,rng_seed,link";

/// Modulation, channel noise and demodulation combined: maps transmitted bits
/// to received LLRs.
pub trait ChannelModel {
    /// Returns one LLR per bit of `bits` after modulation, the channel at
    /// `eb_n0_db` for code rate `rate` (k/n), and demodulation.
    fn transmit_and_demodulate<R: Rng>(
        &self,
        bits: &BitVec,
        eb_n0_db: EbN0Db,
        rate: f64,
        rng: &mut R,
    ) -> Vec<Llr>;

    /// Required divisor of `bits.len()` in
    /// [`ChannelModel::transmit_and_demodulate`]; the uncoded runners round
    /// each batch down to a multiple of it. Defaults to `1`.
    fn batch_alignment(&self) -> usize {
        1
    }

    /// The Es/N0 this channel applies at `eb_n0_db` and code rate `rate`, or
    /// `None` when the channel cannot state one. The runners record it as the
    /// `es_n0_db` field of their `snr_point` tracing span and omit the field
    /// for `None`. Defaults to `None`.
    fn es_n0_db(&self, eb_n0_db: EbN0Db, rate: f64) -> Option<EsN0Db> {
        let _ = (eb_n0_db, rate);
        None
    }

    /// The [`crate::modem::DemapMethod`] whose LLRs this channel produces.
    /// [`SimulationRunner::run_uncoded_ber_with_analysis`] requires it to
    /// equal [`crate::modem::AnalysisCapture::demap_method`]. Defaults to
    /// [`crate::modem::DemapMethod::MaxLog`].
    fn demap_method(&self) -> crate::modem::DemapMethod {
        crate::modem::DemapMethod::MaxLog
    }
}

/// BPSK over AWGN: maps bits to +/-1, adds Gaussian noise of the variance set
/// by Eb/N0 and code rate, and returns the LLRs `2r / sigma^2`.
///
/// Noise is drawn once per symbol on the I axis only;
/// [`crate::modem::ModemChannelAdapter`] is the 2-D pipeline for arbitrary
/// constellations.
///
/// # Panics
///
/// [`ChannelModel::transmit_and_demodulate`] panics if `rate` is not in `(0, 1]`.
#[derive(Debug)]
pub struct BpskAwgnChannel;

impl From<&BpskAwgnChannel> for IdentityPart {
    fn from(channel: &BpskAwgnChannel) -> Self {
        let demap = channel.demap_method().name();
        Self::described(format!("bpsk awgn demap={demap}"))
    }
}

/// Process-wide BPSK reference mapper shared by every frame.
fn bpsk_mapper_f64() -> &'static ReferenceMapper<f64> {
    static MAPPER: OnceLock<ReferenceMapper<f64>> = OnceLock::new();
    MAPPER.get_or_init(|| ReferenceMapper::new(ModemSpec::<f64>::bpsk_with_scalar()))
}

/// Process-wide BPSK reference soft demapper; with `noise_var = 2 * sigma^2`
/// its closed form is `LLR = 2 y / sigma^2`.
fn bpsk_demapper_f64() -> &'static ReferenceSoftDemapper<f64> {
    static DEMAP: OnceLock<ReferenceSoftDemapper<f64>> = OnceLock::new();
    DEMAP.get_or_init(|| ReferenceSoftDemapper::new(ModemSpec::<f64>::bpsk_with_scalar()))
}

impl ChannelModel for BpskAwgnChannel {
    fn transmit_and_demodulate<R: Rng>(
        &self,
        bits: &BitVec,
        eb_n0_db: EbN0Db,
        rate: f64,
        rng: &mut R,
    ) -> Vec<Llr> {
        // Noise is I-axis only (1-D); tests rely on that RNG-stream shape.
        let n = bits.len();
        let channel = AwgnChannel::from_eb_n0_db(eb_n0_db, rate);
        let bits_vec: Vec<bool> = (0..n).map(|i| bits.get(i)).collect();

        let mut tx_i = vec![0.0_f64; n];
        let mut tx_q = vec![0.0_f64; n];
        bpsk_mapper_f64().map_bits(&bits_vec, &mut tx_i, &mut tx_q);

        let received = channel.transmit_symbols(&tx_i, rng);

        let n0 = vec![2.0 * channel.variance(); n];
        let mut llrs = vec![Llr::new(0.0); n];
        let input = DemapInput::<f64> {
            rx_i: &received,
            rx_q: &tx_q, // all zeros — BPSK is I-axis only
            gain_i: None,
            gain_q: None,
            noise_var: &n0,
            method: DemapMethod::ExactLogMap,
        };
        bpsk_demapper_f64().demap_llrs(input, &mut llrs);
        llrs
    }

    /// BPSK exact log-MAP equals the closed form `2r / sigma^2`.
    fn demap_method(&self) -> DemapMethod {
        DemapMethod::ExactLogMap
    }

    fn es_n0_db(&self, eb_n0_db: EbN0Db, rate: f64) -> Option<EsN0Db> {
        Some(eb_n0_db.to_es_n0_db(1, rate))
    }
}

/// Configuration of a Monte Carlo sweep.
#[derive(Debug, Clone)]
pub struct SimulationConfig {
    /// Range of Eb/N0 values to simulate (in dB).
    pub eb_n0_points_db: Vec<EbN0Db>,

    /// Minimum number of block errors to collect before stopping at each SNR point.
    pub min_errors: usize,

    /// Maximum number of frames to transmit per SNR point.
    pub max_frames: usize,

    /// Maximum decoder iterations for iterative decoders.
    pub max_decoder_iterations: usize,

    /// The code, channel and decoder of the sweep, which the runners record
    /// with every result and require of the results that they resume.
    ///
    /// The caller is responsible for its accuracy. The runners compare what
    /// they are given and cannot check it against the encoder, channel and
    /// decoder that run. They add
    /// [`max_decoder_iterations`](Self::max_decoder_iterations). An uncoded
    /// sweep takes [`LinkIdentity::uncoded`], which
    /// [`SimulationRunner::run_uncoded_ber`] supplies itself.
    ///
    /// Any other sweep with `None` runs and writes its output, and resumes
    /// nothing: the runners return [`SimulationError::MissingIdentity`] for a
    /// CSV that holds rows and for any [`checkpoint_dir`](Self::checkpoint_dir).
    ///
    /// # Examples
    ///
    /// A checkpointed sweep of a 5G NR code with its default decoder:
    ///
    /// ```
    /// use gf2_coding::ldpc::nr_5g::{Nr5gRateMatchedDecoder, NrBaseGraph};
    /// use gf2_coding::ldpc::QuasiCyclicLdpc;
    /// use gf2_coding::simulation::{
    ///     BpskAwgnChannel, LinkIdentity, SimulationConfig, SimulationRunner,
    /// };
    /// use gf2_coding::EbN0Db;
    ///
    /// let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
    /// let mut decoder = Nr5gRateMatchedDecoder::new(code.clone());
    ///
    /// # let dir = tempfile::tempdir().unwrap();
    /// # let results = dir.path();
    /// let config = SimulationConfig {
    ///     eb_n0_points_db: vec![EbN0Db(1.0), EbN0Db(3.0)],
    ///     max_frames: 5,
    ///     link: Some(LinkIdentity::new(
    ///         "nr_5g bg=2 n=256 k=121".parse().unwrap(),
    ///         (&BpskAwgnChannel).into(),
    ///         decoder.config().into(),
    ///     )),
    ///     checkpoint_dir: Some(results.join("bg2_n256_k121")),
    ///     ..SimulationConfig::quick_test()
    /// };
    /// let mut sweep =
    ///     || SimulationRunner::run_coded_iterative(&code, &mut decoder, &BpskAwgnChannel, &config);
    /// let first = sweep().unwrap();
    ///
    /// // The same call resumes: it loads finished points and simulates any others.
    /// let resumed = sweep().unwrap();
    /// assert_eq!(resumed.to_csv(true), first.to_csv(true));
    /// ```
    pub link: Option<LinkIdentity>,

    /// Base seed of the sweep. A point's result is fixed by this seed, the
    /// configuration and the point's Eb/N0: each frame draws from its own
    /// stream, [`PointStream::frame_rng`]. With `None` a coded runner continues
    /// with the seed recorded in the CSV at [`output_path`](Self::output_path)
    /// when that file holds rows. Otherwise the runners draw a fresh seed per
    /// call, record it as [`SimulationResult::rng_seed`] and emit it as a
    /// tracing event when `sim-observability` is enabled.
    pub rng_seed: Option<u64>,

    /// Result file of the coded runners. A `.json` path is written once at
    /// the end of the sweep; any other path is CSV, appended per completed SNR
    /// point, and its completed rows are reused on a later run.
    ///
    /// The runner returns [`SimulationError::IncompatibleCsv`] when a seeded
    /// CSV lacks the `avg_iterations_per_frame` header distinguishing decoder
    /// queries from other counts. Choose a new output path for such a file.
    ///
    /// Every CSV row records its base seed and [`link`](Self::link) with the
    /// iteration cap. The runner leaves the file unchanged and
    ///
    /// - panics when a stored row records no seed or another seed than
    ///   [`rng_seed`](Self::rng_seed),
    /// - returns [`SimulationError::IdentityMismatch`] when a stored row records
    ///   no identity or another one.
    ///
    /// Such rows stay valid as counts over their own frames; another path
    /// starts a fresh file. The file does not record the stopping criteria: a
    /// row is reused if its counts reach [`min_errors`](Self::min_errors) or
    /// [`max_frames`](Self::max_frames), and other rows are simulated again.
    pub output_path: Option<PathBuf>,

    /// Directory for per-SNR checkpoint files (`sim-observability` feature).
    ///
    /// When set, the runner writes `<dir>/snr_<index>.json` after each SNR
    /// point and skips completed points on startup. `config_hash.txt` in the
    /// directory and every point file record the BLAKE3 hash of this
    /// configuration and the text of [`link`](Self::link), which is required.
    /// The runner validates all participating checkpoints before starting any
    /// point or writing output, retaining one record per saved point in memory.
    /// Directory access, checkpoint reads and writes, and configuration
    /// mismatches can return a [`SimulationError`].
    ///
    /// The hash covers the random-stream scheme, the points in order,
    /// [`min_errors`](Self::min_errors), [`max_frames`](Self::max_frames),
    /// [`max_decoder_iterations`](Self::max_decoder_iterations), the actual base
    /// seed and [`link`](Self::link). Another link, or none in the file, returns
    /// [`SimulationError::IdentityMismatch`], and any other difference
    /// [`SimulationError::ConfigHashMismatch`]. The files stay unchanged.
    ///
    /// Resume a run started with `rng_seed = None` by supplying its logged
    /// seed, or from a CSV that records it.
    pub checkpoint_dir: Option<PathBuf>,

    /// Path for JSON-lines tracing output (`sim-observability` feature),
    /// opened in append mode.
    ///
    /// The `campaign_start` record holds the base seed.
    pub tracing_log_path: Option<PathBuf>,

    /// Within-SNR heartbeat cadence in frames (`sim-observability` feature).
    ///
    /// When `Some(n)`, sequential coded runners emit a `heartbeat` tracing
    /// event every `n` frames and, with
    /// [`checkpoint_dir`](Self::checkpoint_dir), write an intermediate
    /// checkpoint, from which an interrupted SNR point resumes at its next
    /// frame. The uncoded and parallel runners ignore it.
    pub heartbeat_every_frames: Option<usize>,

    /// Caller-owned interrupt request (`sim-observability` feature).
    ///
    /// Once the runners observe a request, they admit no more SNR points.
    /// They finish in-flight points and flush configured checkpoints before
    /// returning [`SimulationError::Interrupted`]. A sequential coded runner with
    /// [`heartbeat_every_frames`](Self::heartbeat_every_frames) set stops between
    /// frames instead and saves the completed prefix. A failed checkpoint write
    /// returns [`SimulationError::Io`] even when interrupted.
    /// The runners never clear it. A binary that handles SIGINT sets it from
    /// its handler; the library installs no signal handler.
    pub interrupt: Arc<AtomicBool>,
}

/// Default [`SimulationConfig::rng_seed`] of [`SimulationConfig::quick_test`].
pub const QUICK_TEST_SEED: u64 = 0x51C4_7E57;

impl SimulationConfig {
    fn csv_path(&self) -> Option<&Path> {
        self.output_path
            .as_deref()
            .filter(|p| p.extension().and_then(|e| e.to_str()) != Some("json"))
    }

    /// A small sweep for quick tests, seeded with [`QUICK_TEST_SEED`] so a run
    /// is reproducible; set [`rng_seed`](Self::rng_seed) to vary the noise.
    pub fn quick_test() -> Self {
        SimulationConfig {
            eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(3.0), EbN0Db(6.0)],
            min_errors: 100,
            max_frames: 100_000,
            max_decoder_iterations: 50,
            link: None,
            rng_seed: Some(QUICK_TEST_SEED),
            output_path: None,
            checkpoint_dir: None,
            tracing_log_path: None,
            heartbeat_every_frames: None,
            interrupt: Arc::default(),
        }
    }

    /// A dense sweep with tight stopping criteria for BER curves.
    pub fn high_precision() -> Self {
        SimulationConfig {
            eb_n0_points_db: (0..=10).map(|i| EbN0Db(i as f64)).collect(),
            min_errors: 1000,
            max_frames: 10_000_000,
            max_decoder_iterations: 100,
            link: None,
            rng_seed: None,
            output_path: None,
            checkpoint_dir: None,
            tracing_log_path: None,
            heartbeat_every_frames: None,
            interrupt: Arc::default(),
        }
    }

    /// [`link`](Self::link) as the results record it, with the iteration cap.
    fn recorded_link(&self) -> Option<LinkIdentity> {
        let link = self.link.clone()?;
        Some(link.with_max_iterations(self.max_decoder_iterations))
    }

    /// The base seed of a resumable sweep and the rows of its CSV at either
    /// stopping limit, keyed by point. Without a configured seed the rows
    /// decide it. Panics when a row was drawn with another seed, and refuses
    /// rows of another link.
    fn seed_and_stored_rows(&self) -> Result<(u64, StoredRows), SimulationError> {
        let rows = self
            .csv_path()
            .map(|path| load_csv_results(path, self.rng_seed, self.recorded_link().as_ref()))
            .transpose()?
            .unwrap_or_default();
        let recorded = rows.first().and_then(|row| row.rng_seed);
        let seed = recorded.unwrap_or_else(|| self.base_seed());
        let stored = rows
            .into_iter()
            .filter(|row| {
                point_completed(
                    row.num_frame_errors,
                    row.num_frames,
                    self.min_errors,
                    self.max_frames,
                )
            })
            .map(|row| (row.eb_n0_db.into(), row))
            .collect();
        Ok((seed, stored))
    }

    fn base_seed(&self) -> u64 {
        self.rng_seed.unwrap_or_else(|| {
            let seed = rand::random();
            #[cfg(feature = "sim-observability")]
            tracing::info!(name: "simulation_seed", event_type = "simulation_seed", seed);
            seed
        })
    }
}

/// Results at one Eb/N0 point.
#[derive(Debug, Clone)]
pub struct SimulationResult {
    /// Eb/N0 in dB for this operating point.
    pub eb_n0_db: EbN0Db,

    /// Bit error rate (bit errors / total decoded bits).
    pub ber: f64,

    /// Block error rate (frame errors / total frames).
    pub bler: f64,

    /// Average decoder iterations per frame, if applicable.
    pub avg_iterations: Option<f64>,

    /// Decoder queries per decoded message bit. Absent for an empty
    /// population or if any frame lacks a [`DecoderResult::queries`] count.
    /// A reported count of zero contributes zero.
    pub avg_queries_per_bit: Option<f64>,

    /// Total number of decoded message bits.
    pub num_bits: usize,

    /// Total number of bit errors observed.
    pub num_bit_errors: usize,

    /// Total number of frames transmitted.
    pub num_frames: usize,

    /// Total number of frames with at least one bit error.
    pub num_frame_errors: usize,

    /// Base seed the frames were drawn with, set by the runners. `None` for
    /// counts whose seed is not recorded.
    pub rng_seed: Option<u64>,

    /// The code, channel, decoder and iteration cap of the frames, set by the
    /// runners from [`SimulationConfig::link`]. `None` when the sweep has none.
    pub link: Option<LinkIdentity>,
}

impl SimulationResult {
    /// Computes the error rates and decoder averages from totals at one
    /// coded SNR point. `num_bits` counts message bits. An empty population
    /// has zero error rate and no decoder average. Supply the total
    /// `queries` only if the decoder reports a count on every frame.
    /// `rng_seed` and `link` are `None`.
    pub fn from_coded_counts(
        eb_n0_db: EbN0Db,
        num_bits: usize,
        num_bit_errors: usize,
        num_frames: usize,
        num_frame_errors: usize,
        iterations: usize,
        queries: Option<usize>,
    ) -> Self {
        let per_bit = |n: usize| (num_bits > 0).then(|| n as f64 / num_bits as f64);
        let per_frame = |n: usize| (num_frames > 0).then(|| n as f64 / num_frames as f64);
        Self {
            eb_n0_db,
            num_bits,
            num_bit_errors,
            num_frames,
            num_frame_errors,
            ber: per_bit(num_bit_errors).unwrap_or(0.0),
            bler: per_frame(num_frame_errors).unwrap_or(0.0),
            avg_iterations: per_frame(iterations),
            avg_queries_per_bit: queries.and_then(per_bit),
            rng_seed: None,
            link: None,
        }
    }

    /// This result as the sweep of `config` with the base seed `seed` records it.
    fn recorded_by(self, config: &SimulationConfig, seed: u64) -> Self {
        Self {
            rng_seed: Some(seed),
            link: config.recorded_link(),
            ..self
        }
    }

    /// Exports result as a CSV row.
    ///
    /// The order is given by the header in [`SimulationResults::to_csv`].
    /// An unavailable query count, seed or link gives an empty field.
    pub fn to_csv_row(&self) -> String {
        let avg_iter = self
            .avg_iterations
            .map_or_else(String::new, |v| format!("{v}"));
        let avg_q = self
            .avg_queries_per_bit
            .map_or_else(String::new, |v| format!("{v}"));
        let seed = self.rng_seed.map_or_else(String::new, |v| v.to_string());
        let link = self
            .link
            .as_ref()
            .map_or_else(String::new, LinkIdentity::to_string);
        format!(
            "{},{},{},{},{},{},{},{},{},{},{}",
            self.eb_n0_db,
            self.ber,
            self.bler,
            self.num_bits,
            self.num_bit_errors,
            self.num_frames,
            self.num_frame_errors,
            avg_iter,
            avg_q,
            seed,
            link,
        )
    }

    /// Parses a row and its file's header from [`SimulationResults::to_csv`].
    /// The four trailing optional values may be absent, and one that does not
    /// parse counts as absent. Returns `None` if the row cannot be parsed or
    /// the header uses other column semantics.
    pub fn from_csv_row(header: &str, row: &str) -> Option<Self> {
        if header != CSV_HEADER {
            return None;
        }
        let fields: Vec<&str> = row.split(',').collect();
        if fields.len() < 7 {
            return None;
        }
        let eb_n0_db = EbN0Db(fields[0].parse().ok()?);
        let ber = fields[1].parse::<f64>().ok()?;
        let bler = fields[2].parse::<f64>().ok()?;
        let num_bits = fields[3].parse::<usize>().ok()?;
        let num_bit_errors = fields[4].parse::<usize>().ok()?;
        let num_frames = fields[5].parse::<usize>().ok()?;
        let num_frame_errors = fields[6].parse::<usize>().ok()?;
        let avg_iterations = fields.get(7).and_then(|s| s.parse::<f64>().ok());
        let avg_queries_per_bit = fields.get(8).and_then(|s| s.parse::<f64>().ok());
        let rng_seed = fields.get(9).and_then(|s| s.parse::<u64>().ok());
        let link = fields.get(10).and_then(|s| s.parse().ok());
        Some(Self {
            eb_n0_db,
            ber,
            bler,
            avg_iterations,
            avg_queries_per_bit,
            num_bits,
            num_bit_errors,
            num_frames,
            num_frame_errors,
            rng_seed,
            link,
        })
    }

    /// Appends this result as one CSV row to `path`, writing the header first
    /// when the file is missing or empty.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be read or written, or its existing
    /// header cannot distinguish decoder queries from other statistics.
    pub fn append_csv_row_to(&self, path: &Path) {
        use std::io::{BufRead, BufReader};
        match std::fs::File::open(path) {
            Ok(file) => {
                let header = BufReader::new(file)
                    .lines()
                    .next()
                    .transpose()
                    .unwrap_or_else(|e| panic!("Cannot read result CSV {}: {e}", path.display()));
                if header.is_some_and(|h| h != CSV_HEADER) {
                    panic!(
                        "{}",
                        SimulationError::IncompatibleCsv {
                            path: path.to_owned()
                        }
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => panic!("Cannot read result CSV {}: {e}", path.display()),
        }
        self.append_csv_row_unchecked(path);
    }

    /// The caller must have checked the header of any nonempty file.
    fn append_csv_row_unchecked(&self, path: &Path) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap_or_else(|e| panic!("Failed to open {} for append: {e}", path.display()));
        if file.metadata().unwrap().len() == 0 {
            writeln!(file, "{}", CSV_HEADER).unwrap();
        }
        writeln!(file, "{}", self.to_csv_row()).unwrap();
    }

    /// Serializes this result as a JSON object string.
    pub fn to_json(&self) -> String {
        let avg_iter = self
            .avg_iterations
            .map_or("null".to_string(), |v| format!("{v}"));
        let avg_q = self
            .avg_queries_per_bit
            .map_or("null".to_string(), |v| format!("{v}"));
        let seed = self.rng_seed.map_or("null".to_string(), |v| v.to_string());
        // The text form needs no JSON escapes.
        let link = self
            .link
            .as_ref()
            .map_or("null".to_string(), |v| format!("\"{v}\""));
        format!(
            concat!(
                "{{",
                "\"eb_n0_db\":{},",
                "\"ber\":{},",
                "\"bler\":{},",
                "\"num_bits\":{},",
                "\"num_bit_errors\":{},",
                "\"num_frames\":{},",
                "\"num_frame_errors\":{},",
                "\"avg_iterations\":{},",
                "\"avg_queries_per_bit\":{},",
                "\"rng_seed\":{},",
                "\"link\":{}",
                "}}"
            ),
            self.eb_n0_db,
            self.ber,
            self.bler,
            self.num_bits,
            self.num_bit_errors,
            self.num_frames,
            self.num_frame_errors,
            avg_iter,
            avg_q,
            seed,
            link,
        )
    }
}

/// Per-SNR-point results of a sweep, with CSV and JSON export.
#[derive(Clone)]
pub struct SimulationResults {
    /// One result per SNR point, in the order of [`SimulationConfig::eb_n0_points_db`].
    pub points: Vec<SimulationResult>,
}

impl std::fmt::Debug for SimulationResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimulationResults")
            .field("points", &self.points.len())
            .finish_non_exhaustive()
    }
}

impl SimulationResults {
    /// CSV with one row per point; `include_header` prepends the header row.
    pub fn to_csv(&self, include_header: bool) -> String {
        let mut csv = String::new();
        if include_header {
            csv.push_str(CSV_HEADER);
            csv.push('\n');
        }
        for point in &self.points {
            csv.push_str(&point.to_csv_row());
            csv.push('\n');
        }
        csv
    }

    /// JSON array with one object per SNR point.
    pub fn to_json(&self) -> String {
        let entries: Vec<String> = self.points.iter().map(|p| p.to_json()).collect();
        format!("[{}]", entries.join(","))
    }

    /// Writes JSON when `path` ends in `.json`, otherwise CSV with a header.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be created or written.
    pub fn write_to(&self, path: &std::path::Path) {
        let content = if path.extension().and_then(|e| e.to_str()) == Some("json") {
            self.to_json()
        } else {
            self.to_csv(true)
        };
        std::fs::write(path, content).unwrap_or_else(|e| {
            panic!(
                "Failed to write simulation results to {}: {e}",
                path.display()
            )
        });
    }
}

/// The uncoded-BER Monte Carlo loop behind
/// [`SimulationRunner::run_uncoded_ber_with_channel`] and
/// [`SimulationRunner::run_uncoded_ber_with_analysis`].
#[inline]
fn run_uncoded_ber_with_channel_impl<C: ChannelModel>(
    channel: &C,
    config: &SimulationConfig,
    mut capture: Option<&mut AnalysisCapture<'_>>,
) -> Result<Vec<SimulationResult>, SimulationError> {
    let base_seed = config.base_seed();
    #[cfg(feature = "sim-observability")]
    let (config_hash, mut checkpoints) = config.checkpoints(base_seed)?;
    #[cfg(feature = "sim-observability")]
    let _tracing_guard = setup_tracing_guard(config);
    #[cfg(feature = "sim-observability")]
    let _campaign_guard = start_campaign(&config_hash, base_seed);

    /// A multiple of every common `bits_per_symbol` (1, 2, 3, 4, 5, 6, 8, 10,
    /// 12, 15, 16).
    const UNCODED_MODEM_BATCH_BITS: usize = 960;

    let alignment = channel.batch_alignment().max(1);

    // `PerBitLlrStats::accumulate` checks lengths only, so a capture whose
    // `bits_per_symbol` differs from the channel alignment would accumulate
    // meaningless per-position statistics unnoticed.
    if let Some(cap) = capture.as_deref() {
        assert_eq!(
            cap.bits_per_symbol() as usize,
            alignment,
            "AnalysisCapture bits_per_symbol ({}) must equal channel.batch_alignment() \
             ({}) — a mismatched capture would silently collapse per-position statistics",
            cap.bits_per_symbol(),
            alignment,
        );
        // Per-bit MI / GMI semantics differ between exact log-MAP and max-log
        // (see `crate::modem::analysis::gmi_bits`), so one accumulator must not
        // mix methods.
        let channel_method = channel.demap_method();
        assert_eq!(
            cap.demap_method(),
            channel_method,
            "AnalysisCapture was tagged with {:?} but the channel produces {:?} LLRs — \
             rebuild the capture via `AnalysisCapture::with_method(...)` so the per-bit \
             MI / GMI numbers are interpretable",
            cap.demap_method(),
            channel_method,
        );
    }

    // Allocated only on the analysis-enabled path and reused across batches.
    let mut truth_scratch: Option<Vec<bool>> = if capture.is_some() {
        Some(Vec::with_capacity(UNCODED_MODEM_BATCH_BITS))
    } else {
        None
    };

    let mut results = Vec::with_capacity(config.eb_n0_points_db.len());
    for (snr_idx, &eb_n0_db) in config.eb_n0_points_db.iter().enumerate() {
        #[cfg(feature = "sim-observability")]
        check_interrupt(config)?;
        #[cfg(feature = "sim-observability")]
        let ckpt_resume = checkpoints.remove(&snr_idx);
        #[cfg(feature = "sim-observability")]
        if let Some(ref ckpt) = ckpt_resume {
            if ckpt.completed {
                let ber = if ckpt.total_bits > 0 {
                    ckpt.total_bit_errors as f64 / ckpt.total_bits as f64
                } else {
                    0.0
                };
                results.push(SimulationResult {
                    eb_n0_db,
                    ber,
                    bler: 0.0,
                    avg_iterations: None,
                    avg_queries_per_bit: None,
                    num_bits: ckpt.total_bits,
                    num_bit_errors: ckpt.total_bit_errors,
                    num_frames: 0,
                    num_frame_errors: 0,
                    rng_seed: Some(base_seed),
                    link: config.recorded_link(),
                });
                continue;
            }
        }

        #[cfg(feature = "sim-observability")]
        let _snr_guard =
            snr_point_span(eb_n0_db, channel.es_n0_db(eb_n0_db, 1.0), config).entered();

        #[cfg(not(feature = "sim-observability"))]
        let _ = snr_idx;

        #[cfg_attr(not(feature = "sim-observability"), allow(unused_variables))]
        let point_start = Instant::now();
        let mut total_bits = 0usize;
        let mut total_errors = 0usize;
        let stream = PointStream::new(base_seed, eb_n0_db);
        let mut batch = 0;

        while total_errors < config.min_errors && total_bits < config.max_frames {
            let remaining = config.max_frames - total_bits;
            let mut batch_size = UNCODED_MODEM_BATCH_BITS.min(remaining);
            batch_size -= batch_size % alignment;
            if batch_size == 0 {
                break;
            }
            // A batch is the frame of the uncoded sweep's random streams.
            let mut rng = stream.frame_rng(batch);
            batch += 1;
            let bits = BitVec::random(batch_size, &mut rng);
            // Uncoded => rate = 1.0.
            let llrs = channel.transmit_and_demodulate(&bits, eb_n0_db, 1.0, &mut rng);
            debug_assert_eq!(llrs.len(), batch_size);

            if let (Some(cap), Some(scratch)) = (capture.as_deref_mut(), truth_scratch.as_mut()) {
                scratch.clear();
                scratch.reserve(batch_size);
                for i in 0..batch_size {
                    scratch.push(bits.get(i));
                }
                cap.accumulate_slice(&llrs, scratch);
            }

            let errors = (0..batch_size)
                .filter(|&i| {
                    // Positive LLR => bit 0, negative => bit 1.
                    // Ties (0.0) map to bit 0, matching the
                    // framework hard-decision convention.
                    let decoded_bit = llrs[i].value() < 0.0;
                    bits.get(i) != decoded_bit
                })
                .count();

            total_bits += batch_size;
            total_errors += errors;
        }

        let ber = if total_bits > 0 {
            total_errors as f64 / total_bits as f64
        } else {
            0.0
        };

        #[cfg(feature = "sim-observability")]
        tracing::info!(
            name: "snr_completed",
            event_type = "snr_completed",
            snr_index = snr_idx,
            eb_n0_db = eb_n0_db.0,
            fer = 0.0_f64, // uncoded: no frame errors concept
            ber = ber,
            mean_iters = Option::<f64>::None,
            elapsed_seconds = point_start.elapsed().as_secs_f64(),
        );

        #[cfg(feature = "sim-observability")]
        if let Some(ref ckpt_dir) = config.checkpoint_dir {
            let ckpt = SnrCheckpoint {
                snr_index: snr_idx,
                eb_n0_db: Some(eb_n0_db),
                frames_completed: 0, // uncoded: no frame concept
                errors_accumulated: 0,
                total_iterations: 0,
                decoder_queries: None,
                total_bits,
                total_bit_errors: total_errors,
                frames_target: config.max_frames,
                errors_target: config.min_errors,
                completed: true,
                config_hash,
                link: config.recorded_link(),
            };
            write_checkpoint_atomic(&checkpoint_path(ckpt_dir, snr_idx), &ckpt)?;
        }

        // Checked after the SNR-boundary checkpoint is on disk.
        #[cfg(feature = "sim-observability")]
        if is_interrupted(config) {
            tracing::info!(
                name: "campaign_interrupted",
                event_type = "campaign_interrupted",
                last_snr_index = snr_idx,
                last_eb_n0_db = eb_n0_db.0,
            );
            return Err(SimulationError::Interrupted);
        }

        results.push(SimulationResult {
            eb_n0_db,
            ber,
            bler: 0.0,
            avg_iterations: None,
            avg_queries_per_bit: None,
            num_bits: total_bits,
            num_bit_errors: total_errors,
            num_frames: 0,
            num_frame_errors: 0,
            rng_seed: Some(base_seed),
            link: config.recorded_link(),
        });
    }
    #[cfg(feature = "sim-observability")]
    check_interrupt(config)?;
    Ok(results)
}

/// Entry points for uncoded and coded Monte Carlo sweeps.
#[derive(Debug)]
pub struct SimulationRunner;

impl SimulationRunner {
    /// Runs a coded simulation in configured SNR order. `simulate` receives
    /// the point's index in the list, its Eb/N0 and its random streams for
    /// each missing result. A stochastic callback draws frame `i` from
    /// [`PointStream::frame_rng`]`(i)`; the index serves progress reports,
    /// since a result that uses it depends on the list. `simulate` returns
    /// the point's count-derived rates and decoder averages, as in
    /// [`SimulationResult::from_coded_counts`]. A CSV row is complete at
    /// either stopping limit. Completed checkpoints take precedence over CSV.
    /// With `sim-observability`, a set [`SimulationConfig::interrupt`]
    /// stops the sweep after the in-flight point finishes.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// An incompatible [`SimulationConfig::output_path`] header returns
    /// [`SimulationError::IncompatibleCsv`]. A CSV with rows of another
    /// [`SimulationConfig::link`] returns [`SimulationError::IdentityMismatch`],
    /// and a configuration without a link [`SimulationError::MissingIdentity`].
    ///
    /// # Panics
    ///
    /// As [`SimulationConfig::output_path`], or if the output cannot be written.
    pub fn run_points(
        config: &SimulationConfig,
        mut simulate: impl FnMut(usize, EbN0Db, PointStream) -> SimulationResult,
    ) -> Result<SimulationResults, SimulationError> {
        let (base_seed, stored) = config.seed_and_stored_rows()?;
        let csv = config.csv_path();
        #[cfg(feature = "sim-observability")]
        let (hash, mut checkpoints) = config.checkpoints(base_seed)?;
        #[cfg(feature = "sim-observability")]
        let _tracing_guard = setup_tracing_guard(config);
        #[cfg(feature = "sim-observability")]
        let _campaign_guard = start_campaign(&hash, base_seed);
        let mut points = Vec::with_capacity(config.eb_n0_points_db.len());
        for (index, &db) in config.eb_n0_points_db.iter().enumerate() {
            #[cfg(feature = "sim-observability")]
            {
                check_interrupt(config)?;
                if let Some(saved) = checkpoints
                    .remove(&index)
                    .filter(|p| p.completed)
                    .map(|p| p.result(db))
                {
                    points.push(saved.recorded_by(config, base_seed));
                    continue;
                }
            }
            if let Some(saved) = stored_result(&stored, db) {
                points.push(saved);
                continue;
            }
            let point =
                simulate(index, db, PointStream::new(base_seed, db)).recorded_by(config, base_seed);
            #[cfg(feature = "sim-observability")]
            save_completed_point(config, &hash, index, &point)?;
            if let Some(path) = csv {
                point.append_csv_row_unchecked(path);
            }
            points.push(point);
        }
        #[cfg(feature = "sim-observability")]
        check_interrupt(config)?;
        let results = SimulationResults { points };
        if let Some(path) = &config.output_path {
            results.write_to(path);
        }
        Ok(results)
    }

    /// Simulates uncoded BPSK over AWGN; equals
    /// [`SimulationRunner::run_uncoded_ber_with_channel`] with [`BpskAwgnChannel`]
    /// and, as [`SimulationConfig::link`], [`LinkIdentity::uncoded`] over that
    /// channel. `config.link` can stay `None`.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::WrongLink`] if `config.link` names another
    /// link, [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// # Panics
    ///
    /// As [`SimulationRunner::run_uncoded_ber_with_channel`].
    pub fn run_uncoded_ber(
        config: &SimulationConfig,
    ) -> Result<Vec<SimulationResult>, SimulationError> {
        let given = config.recorded_link();
        let config = SimulationConfig {
            link: Some(LinkIdentity::uncoded((&BpskAwgnChannel).into())),
            ..config.clone()
        };
        if let (Some(given), Some(actual)) = (given, config.recorded_link()) {
            if given != actual {
                return Err(SimulationError::WrongLink {
                    given: Box::new(given),
                    actual: Box::new(actual),
                });
            }
        }
        Self::run_uncoded_ber_with_channel(&BpskAwgnChannel, &config)
    }

    /// Uncoded BER sweep through any [`ChannelModel`].
    ///
    /// Hard decision on the returned LLRs: positive LLR => bit 0, negative =>
    /// bit 1, a tie => bit 0. The channel is called with `rate = 1.0` on
    /// batches of at most 960 bits, rounded down to a multiple of
    /// [`ChannelModel::batch_alignment`]. A batch is one frame of the random
    /// streams: batch `i` of a point draws its bits and noise from
    /// [`PointStream::frame_rng`]`(i)`. With another batch length the
    /// same seed gives other bits and noise, so a point's counts belong to the
    /// channel's alignment.
    ///
    /// Each SNR point stops at `config.min_errors` bit errors or
    /// `config.max_frames` transmitted bits; `max_decoder_iterations` and
    /// `heartbeat_every_frames` are unused. With `sim-observability`, a
    /// checkpoint is written per completed SNR point, completed points are
    /// skipped on resume, and [`SimulationConfig::interrupt`] stops the sweep
    /// at the next SNR boundary.
    ///
    /// Returns one [`SimulationResult`] per entry of `config.eb_n0_points_db`
    /// with `num_bits` and `num_bit_errors` populated; the frame counts stay 0.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the channel returns the wrong number of LLRs.
    ///
    /// # Complexity
    ///
    /// O(SNR_points * max_frames * channel_time).
    pub fn run_uncoded_ber_with_channel<C: ChannelModel>(
        channel: &C,
        config: &SimulationConfig,
    ) -> Result<Vec<SimulationResult>, SimulationError> {
        run_uncoded_ber_with_channel_impl(channel, config, None)
    }

    /// [`SimulationRunner::run_uncoded_ber_with_channel`] with per-bit LLR
    /// analysis capture: when `capture` is `Some`, each post-demap
    /// `(llrs, truth_bits)` batch is forwarded to it before errors are counted.
    ///
    /// One capture accumulates over every entry of `config.eb_n0_points_db`;
    /// for per-SNR statistics run one SNR point per call with a fresh
    /// [`crate::modem::analysis::PerBitLlrStats`].
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// # Panics
    ///
    /// Panics before the first batch if `capture` is `Some` and its
    /// `bits_per_symbol()` differs from `channel.batch_alignment()` or its
    /// `demap_method()` differs from `channel.demap_method()`, and under the
    /// conditions of [`SimulationRunner::run_uncoded_ber_with_channel`].
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_coding::modem::analysis::PerBitLlrStats;
    /// use gf2_coding::modem::{AnalysisCapture, DemapMethod};
    /// use gf2_coding::simulation::{
    ///     BpskAwgnChannel, SimulationConfig, SimulationRunner,
    /// };
    ///
    /// let mut config = SimulationConfig::quick_test();
    /// config.eb_n0_points_db = vec![gf2_coding::EbN0Db(6.0)];
    /// config.min_errors = 1;
    /// config.max_frames = 2_000;
    /// let channel = BpskAwgnChannel;
    ///
    /// let mut stats = PerBitLlrStats::new(1);
    /// // BpskAwgnChannel advertises DemapMethod::ExactLogMap; the
    /// // capture must be tagged to match or the runner will panic.
    /// let mut capture =
    ///     AnalysisCapture::with_method(&mut stats, DemapMethod::ExactLogMap);
    /// let results = SimulationRunner::run_uncoded_ber_with_analysis(
    ///     &channel,
    ///     &config,
    ///     Some(&mut capture),
    /// ).unwrap();
    /// assert_eq!(results.len(), 1);
    /// let report = stats.report();
    /// assert_eq!(report.len(), 1);
    /// assert!(report[0].bit0.count() + report[0].bit1.count() > 0);
    /// ```
    ///
    /// # Complexity
    ///
    /// That of [`SimulationRunner::run_uncoded_ber_with_channel`] plus O(bits)
    /// accumulator work when capturing.
    pub fn run_uncoded_ber_with_analysis<C: ChannelModel>(
        channel: &C,
        config: &SimulationConfig,
        capture: Option<&mut AnalysisCapture<'_>>,
    ) -> Result<Vec<SimulationResult>, SimulationError> {
        run_uncoded_ber_with_channel_impl(channel, config, capture)
    }

    /// CSV for a slice of results; `include_header` prepends the header row.
    pub fn results_to_csv(results: &[SimulationResult], include_header: bool) -> String {
        let wrapper = SimulationResults {
            points: results.to_vec(),
        };
        wrapper.to_csv(include_header)
    }
}

/// Replaces the extension of `csv_path` with `progress.jsonl`.
fn progress_path_for(csv_path: &Path) -> PathBuf {
    csv_path.with_extension("progress.jsonl")
}

/// Reads the rows of a result CSV for resuming; a missing or empty file has
/// none. Panics if the file cannot be read or its rows fail to record one
/// seed, equal to `seed` when given. Rejects incompatible headers and rows
/// that do not all record `link`, and any row when `link` is `None`. Nothing
/// else about the sweep is checked.
fn load_csv_results(
    path: &Path,
    seed: Option<u64>,
    link: Option<&LinkIdentity>,
) -> Result<Vec<SimulationResult>, SimulationError> {
    let refuse = |stored: &str, requested: &str| -> ! {
        panic!(
            "Result CSV seed mismatch at {}.\n  stored:    {stored}\n  requested: {requested}\n\
             The file is unchanged, and its rows stay valid as counts over their own frames. \
             Resume with the seed the rows record, if any. To start a fresh file, \
             choose another output path or move this file away.",
            path.display()
        )
    };
    let requested = seed.map_or_else(|| "the recorded seed".to_owned(), |s| s.to_string());
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => panic!("Cannot read result CSV {}: {e}", path.display()),
    };
    let mut lines = content.lines();
    let Some(header) = lines.next() else {
        return Ok(Vec::new());
    };
    if header != CSV_HEADER {
        if !header.split(',').any(|column| column == "rng_seed") {
            refuse("no seed", &requested);
        }
        if CSV_HEADER.strip_suffix(",link") == Some(header) {
            resume::check_link(path, None, link)?;
        }
        return Err(SimulationError::IncompatibleCsv {
            path: path.to_owned(),
        });
    }
    let rows: Vec<_> = lines
        .filter_map(|line| SimulationResult::from_csv_row(header, line.trim()))
        .collect();
    let mut expected = seed;
    for row in &rows {
        let Some(stored) = row.rng_seed else {
            refuse("no seed", &requested);
        };
        let expected = *expected.get_or_insert(stored);
        if stored != expected {
            refuse(&stored.to_string(), &expected.to_string());
        }
    }
    for row in &rows {
        resume::check_link(path, row.link.as_ref(), link)?;
    }
    Ok(rows)
}

/// The result stored for the point `eb_n0_db`, which it carries as configured.
fn stored_result(stored: &StoredRows, eb_n0_db: EbN0Db) -> Option<SimulationResult> {
    let result = stored.get(&eb_n0_db.into())?.clone();
    Some(SimulationResult { eb_n0_db, ..result })
}

fn point_completed(errors: usize, frames: usize, min_errors: usize, max_frames: usize) -> bool {
    errors >= min_errors || frames >= max_frames
}

/// Accumulator for per-SNR-point statistics during simulation.
struct SnrAccumulator {
    eb_n0_db: EbN0Db,
    total_bit_errors: usize,
    total_bits: usize,
    total_frame_errors: usize,
    total_frames: usize,
    total_iterations: usize,
    decoder_queries: Option<usize>,
    k: usize,
    start_time: Instant,
    last_progress_time: Instant,
    progress_count: usize,
    /// Set to `true` after the first JSONL write failure so we only warn once.
    progress_write_warned: bool,
}

impl SnrAccumulator {
    fn new(eb_n0_db: EbN0Db, k: usize) -> Self {
        let now = Instant::now();
        Self {
            eb_n0_db,
            total_bit_errors: 0,
            total_bits: 0,
            total_frame_errors: 0,
            total_frames: 0,
            total_iterations: 0,
            decoder_queries: Some(0),
            k,
            start_time: now,
            last_progress_time: now,
            progress_count: 0,
            progress_write_warned: false,
        }
    }

    /// Continues from the totals of a partial checkpoint.
    #[cfg(feature = "sim-observability")]
    fn restore(&mut self, ckpt: &SnrCheckpoint) {
        self.total_frames = ckpt.frames_completed;
        self.total_frame_errors = ckpt.errors_accumulated;
        self.total_iterations = ckpt.total_iterations;
        self.decoder_queries = ckpt.decoder_queries;
        self.total_bits = ckpt.total_bits;
        self.total_bit_errors = ckpt.total_bit_errors;
    }

    /// Writes the totals as a partial checkpoint into `dir`.
    #[cfg(feature = "sim-observability")]
    fn write_partial_checkpoint(
        &self,
        dir: &Path,
        ctx: &SnrPointContext<'_>,
    ) -> Result<(), SimulationError> {
        let ckpt = SnrCheckpoint {
            snr_index: ctx.snr_index,
            eb_n0_db: Some(self.eb_n0_db),
            frames_completed: self.total_frames,
            errors_accumulated: self.total_frame_errors,
            total_iterations: self.total_iterations,
            decoder_queries: self.decoder_queries,
            total_bits: self.total_bits,
            total_bit_errors: self.total_bit_errors,
            frames_target: ctx.config.max_frames,
            errors_target: ctx.config.min_errors,
            completed: false,
            config_hash: *ctx.config_hash,
            link: ctx.config.recorded_link(),
        };
        write_checkpoint_atomic(&checkpoint_path(dir, ctx.snr_index), &ckpt)
    }

    fn record_decoded_message(&mut self, message: &BitVec, result: DecoderResult) {
        assert_eq!(
            result.decoded_bits.len(),
            message.len(),
            "coded simulation requires decoded message bits in the encoder's message order"
        );
        self.record_frame(
            count_bit_errors(message, &result.decoded_bits),
            result.iterations,
            result.queries,
        );
    }

    fn record_frame(&mut self, bit_errors: usize, iterations: usize, queries: Option<usize>) {
        self.total_bit_errors += bit_errors;
        self.total_bits += self.k;
        self.total_frames += 1;
        if bit_errors > 0 {
            self.total_frame_errors += 1;
        }
        self.total_iterations += iterations;
        self.decoder_queries = self
            .decoder_queries
            .zip(queries)
            .map(|(total, frame)| total + frame);
    }

    fn should_stop(&self, min_errors: usize, max_frames: usize) -> bool {
        point_completed(
            self.total_frame_errors,
            self.total_frames,
            min_errors,
            max_frames,
        )
    }

    /// Returns `true` if enough wall-clock time has elapsed for a JSONL
    /// progress entry: 10 seconds for the first entry, then 60 seconds.
    fn should_write_progress(&self) -> bool {
        let elapsed = self.last_progress_time.elapsed();
        let threshold = if self.progress_count == 0 {
            std::time::Duration::from_secs(10)
        } else {
            std::time::Duration::from_secs(60)
        };
        elapsed >= threshold
    }

    /// Appends a JSONL progress entry under [`JSONL_WRITE_LOCK`]; a write
    /// failure is reported as a tracing warning when observability is enabled.
    fn write_progress_entry(&mut self, path: &Path) {
        use std::io::Write;

        let elapsed_s = self.start_time.elapsed().as_secs_f64();
        let bler_estimate = if self.total_frames > 0 {
            self.total_frame_errors as f64 / self.total_frames as f64
        } else {
            0.0
        };
        let entry = format!(
            concat!(
                "{{\"type\":\"progress\",",
                "\"timestamp\":\"{}\",",
                "\"eb_n0_db\":{},",
                "\"frames\":{},",
                "\"frame_errors\":{},",
                "\"bler_estimate\":{},",
                "\"elapsed_s\":{:.1}}}"
            ),
            chrono_like_timestamp(),
            self.eb_n0_db,
            self.total_frames,
            self.total_frame_errors,
            bler_estimate,
            elapsed_s,
        );
        let _guard = JSONL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{entry}"));
        drop(_guard);
        if let Err(e) = result {
            if !self.progress_write_warned {
                warn_progress_write(path, &e);
                self.progress_write_warned = true;
            }
        }
        self.last_progress_time = Instant::now();
        self.progress_count += 1;
    }

    fn elapsed(&self) -> std::time::Duration {
        self.start_time.elapsed()
    }

    #[cfg(feature = "sim-observability")]
    fn should_heartbeat(&self, every_frames: usize) -> bool {
        every_frames > 0 && self.total_frames > 0 && self.total_frames.is_multiple_of(every_frames)
    }

    fn into_result(self) -> SimulationResult {
        SimulationResult::from_coded_counts(
            self.eb_n0_db,
            self.total_bits,
            self.total_bit_errors,
            self.total_frames,
            self.total_frame_errors,
            self.total_iterations,
            self.decoder_queries,
        )
    }
}

/// Reports a failed JSONL append as a tracing warning.
fn warn_progress_write(path: &Path, error: &std::io::Error) {
    #[cfg(feature = "sim-observability")]
    tracing::warn!(path = %path.display(), error = %error, "failed to write JSONL simulation progress");
    #[cfg(not(feature = "sim-observability"))]
    let _ = (path, error);
}

/// The one `point_complete` JSONL schema, shared by the sequential and parallel paths.
fn append_point_complete_jsonl(
    path: &Path,
    result: &SimulationResult,
    elapsed: Duration,
) -> std::io::Result<()> {
    use std::io::Write;
    let _guard = JSONL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let elapsed_s = elapsed.as_secs_f64();
    let avg_iter = result
        .avg_iterations
        .map_or("null".to_string(), |v| format!("{v}"));
    let avg_q = result
        .avg_queries_per_bit
        .map_or("null".to_string(), |v| format!("{v}"));
    let entry = format!(
        concat!(
            "{{\"type\":\"point_complete\",",
            "\"timestamp\":\"{}\",",
            "\"eb_n0_db\":{},",
            "\"ber\":{},",
            "\"bler\":{},",
            "\"num_bits\":{},",
            "\"num_bit_errors\":{},",
            "\"num_frames\":{},",
            "\"num_frame_errors\":{},",
            "\"avg_iterations\":{},",
            "\"avg_queries_per_bit\":{},",
            "\"elapsed_s\":{:.1}}}"
        ),
        chrono_like_timestamp(),
        result.eb_n0_db,
        result.ber,
        result.bler,
        result.num_bits,
        result.num_bit_errors,
        result.num_frames,
        result.num_frame_errors,
        avg_iter,
        avg_q,
        elapsed_s,
    );
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{entry}")
}

/// Returns an ISO 8601 timestamp string (`YYYY-MM-DDTHH:MM:SS`) without external dependencies.
fn chrono_like_timestamp() -> String {
    use std::time::SystemTime;
    match SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => {
            let secs = d.as_secs();
            // Manual UTC breakdown — avoids adding chrono as a dependency.
            let days = secs / 86400;
            let time_of_day = secs % 86400;
            let hours = time_of_day / 3600;
            let minutes = (time_of_day % 3600) / 60;
            let seconds = time_of_day % 60;

            // `civil_from_days` of `@/citation/Hinnant2021`.
            let z = days as i64 + 719468;
            let era = if z >= 0 { z } else { z - 146096 } / 146097;
            let doe = (z - era * 146097) as u64; // day of era [0, 146096]
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // year of era [0, 399]
            let y = yoe as i64 + era * 400;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year [0, 365]
            let mp = (5 * doy + 2) / 153; // [0, 11]
            let d = doy - (153 * mp + 2) / 5 + 1; // day [1, 31]
            let m = if mp < 10 { mp + 3 } else { mp - 9 }; // month [1, 12]
            let y = if m <= 2 { y + 1 } else { y };

            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                y, m, d, hours, minutes, seconds
            )
        }
        Err(_) => "1970-01-01T00:00:00".to_string(),
    }
}

/// Counts differing bits over the common prefix plus the length difference of
/// the two vectors.
pub fn count_bit_errors(original: &BitVec, decoded: &BitVec) -> usize {
    if original.len() == decoded.len() {
        let mut diff = original.clone();
        diff.xor_into(decoded);
        diff.count_ones()
    } else {
        let len = original.len().min(decoded.len());
        let mut errors = 0;
        for i in 0..len {
            if original.get(i) != decoded.get(i) {
                errors += 1;
            }
        }
        errors + original.len().abs_diff(decoded.len())
    }
}

/// Parameters of one SNR point shared by the simulation entry points.
struct SnrPointContext<'a> {
    eb_n0_db: EbN0Db,
    rate: f64,
    config: &'a SimulationConfig,
    stream: PointStream,
    progress_path: Option<&'a Path>,
    #[cfg(feature = "sim-observability")]
    snr_index: usize,
    #[cfg(feature = "sim-observability")]
    config_hash: &'a ConfigHash,
    /// Heartbeat cadence of a runner that can stop within a point.
    #[cfg(feature = "sim-observability")]
    heartbeat_every_frames: Option<usize>,
    /// Partial checkpoint from which the point continues.
    #[cfg(feature = "sim-observability")]
    partial: Option<&'a SnrCheckpoint>,
}

/// The frame loop of one SNR point: stopping rule, progress entries,
/// heartbeats and the within-point interrupt. `decode_frame` maps one frame's
/// channel LLRs to a [`DecoderResult`]. Frame `i` draws from stream `i` of the
/// point, so a point that continues from a partial checkpoint reproduces an
/// uninterrupted one. Returns the result and the time spent.
fn simulate_single_point<E, C, F>(
    encoder: &E,
    channel: &C,
    ctx: &SnrPointContext<'_>,
    mut decode_frame: F,
) -> Result<(SimulationResult, Duration), SimulationError>
where
    E: BinaryBlockCode + BlockEncoder,
    C: ChannelModel,
    F: FnMut(&[crate::llr::Llr]) -> DecoderResult,
{
    let eb_n0_db = ctx.eb_n0_db;
    let config = ctx.config;
    let k = encoder.k();

    let mut acc = SnrAccumulator::new(eb_n0_db, k);
    #[cfg(feature = "sim-observability")]
    if let Some(partial) = ctx.partial {
        acc.restore(partial);
    }

    while !acc.should_stop(config.min_errors, config.max_frames) {
        #[cfg(feature = "sim-observability")]
        if ctx.heartbeat_every_frames.is_some() && is_interrupted(config) {
            if let Some(dir) = &config.checkpoint_dir {
                acc.write_partial_checkpoint(dir, ctx)?;
                tracing::info!(
                    name: "interrupt_checkpoint_flushed",
                    event_type = "interrupt_checkpoint_flushed",
                    snr_index = ctx.snr_index,
                    eb_n0_db = eb_n0_db.0,
                    frames_completed = acc.total_frames,
                );
            }
            return Err(SimulationError::Interrupted);
        }

        let mut rng = ctx.stream.frame_rng(acc.total_frames);
        let message = BitVec::random(k, &mut rng);
        let codeword = encoder
            .encode(&message)
            .expect("a message of length k encodes");
        let llrs = channel.transmit_and_demodulate(&codeword, eb_n0_db, ctx.rate, &mut rng);

        let result = decode_frame(&llrs);
        acc.record_decoded_message(&message, result);

        if let Some(pp) = ctx.progress_path {
            if acc.should_write_progress() {
                acc.write_progress_entry(pp);
            }
        }

        #[cfg(feature = "sim-observability")]
        if ctx
            .heartbeat_every_frames
            .is_some_and(|every| acc.should_heartbeat(every))
        {
            tracing::info!(
                name: "heartbeat",
                event_type = "heartbeat",
                snr_index = ctx.snr_index,
                eb_n0_db = eb_n0_db.0,
                frames_completed = acc.total_frames,
                errors_so_far = acc.total_frame_errors,
                elapsed_seconds = acc.elapsed().as_secs_f64(),
            );
            if let Some(dir) = &config.checkpoint_dir {
                acc.write_partial_checkpoint(dir, ctx)?;
            }
        }
    }

    let point_elapsed = acc.elapsed();
    Ok((acc.into_result(), point_elapsed))
}

/// Emits the `snr_completed` event of a coded point.
#[cfg(feature = "sim-observability")]
fn log_snr_completed(snr_index: usize, result: &SimulationResult, elapsed: Duration) {
    tracing::info!(
        name: "snr_completed",
        event_type = "snr_completed",
        snr_index,
        eb_n0_db = result.eb_n0_db.0,
        fer = result.bler,
        ber = result.ber,
        mean_iters = result.avg_iterations,
        elapsed_seconds = elapsed.as_secs_f64(),
    );
}

/// Collects results of parallel SNR-point workers; its `Mutex` serializes
/// result storage, CSV append, and the `point_complete` JSONL entry.
#[derive(Debug)]
struct ParallelResultCollector {
    /// Results indexed by SNR point index; `None` until completed.
    results: Vec<Option<SimulationResult>>,
    /// Path for CSV output (if configured and not JSON).
    output_path: Option<PathBuf>,
    progress_path: Option<PathBuf>,
    completed_count: usize,
    /// Set to `true` after the first JSONL write failure so we only warn once.
    progress_write_warned: bool,
}

impl ParallelResultCollector {
    fn new(
        total_points: usize,
        output_path: Option<PathBuf>,
        progress_path: Option<PathBuf>,
    ) -> Self {
        Self {
            results: vec![None; total_points],
            output_path,
            progress_path,
            completed_count: 0,
            progress_write_warned: false,
        }
    }

    /// Stores a point restored from a completed checkpoint or CSV row. Its row and log entry
    /// belong to the run that produced it, so no output is written.
    fn record_resumed_point(&mut self, index: usize, result: SimulationResult) {
        self.results[index] = Some(result);
        self.completed_count += 1;
    }

    /// Stores the result and performs the completion I/O; called under the collector's `Mutex`.
    fn record_completed_point(
        &mut self,
        index: usize,
        result: SimulationResult,
        point_elapsed: Duration,
    ) {
        self.results[index] = Some(result.clone());
        self.completed_count += 1;

        if let Some(ref path) = self.output_path {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                result.append_csv_row_unchecked(path);
            }
        }

        if let Some(pp) = self.progress_path.clone() {
            self.write_point_complete_entry(&pp, &result, point_elapsed);
        }
    }

    fn write_point_complete_entry(
        &mut self,
        path: &Path,
        result: &SimulationResult,
        elapsed: Duration,
    ) {
        if let Err(e) = append_point_complete_jsonl(path, result, elapsed) {
            if !self.progress_write_warned {
                warn_progress_write(path, &e);
                self.progress_write_warned = true;
            }
        }
    }

    /// Collects all results in index order. Panics if any slot is still `None`.
    fn into_results(self) -> Vec<SimulationResult> {
        self.results
            .into_iter()
            .enumerate()
            .map(|(i, opt)| opt.unwrap_or_else(|| panic!("SNR point {i} was never completed")))
            .collect()
    }
}

/// Sequential SNR sweep behind `run_coded`, `run_coded_iterative` and
/// `run_with_decoder`: CSV resume, progress, incremental CSV, JSONL logging
/// checkpoints and the final file write around a per-frame `decode_frame`
/// closure.
fn run_sequential_sweep<E, C, F>(
    encoder: &E,
    channel: &C,
    config: &SimulationConfig,
    mut decode_frame: F,
) -> Result<SimulationResults, SimulationError>
where
    E: BinaryBlockCode + BlockEncoder,
    C: ChannelModel,
    F: FnMut(&[crate::llr::Llr]) -> DecoderResult,
{
    let (base_seed, existing) = config.seed_and_stored_rows()?;
    #[cfg(feature = "sim-observability")]
    let (config_hash, mut checkpoints) = config.checkpoints(base_seed)?;
    #[cfg(feature = "sim-observability")]
    let _tracing_guard = setup_tracing_guard(config);
    #[cfg(feature = "sim-observability")]
    let _campaign_guard = start_campaign(&config_hash, base_seed);

    let n = encoder.n();
    let k = encoder.k();
    let rate = k as f64 / n as f64;

    let progress_path = config.output_path.as_ref().map(|p| progress_path_for(p));

    let mut points = Vec::with_capacity(config.eb_n0_points_db.len());

    for (point_idx, &eb_n0_db) in config.eb_n0_points_db.iter().enumerate() {
        #[cfg(not(feature = "sim-observability"))]
        let _ = point_idx;
        #[cfg(feature = "sim-observability")]
        check_interrupt(config)?;

        // A checkpoint takes precedence over the CSV row.
        #[cfg(feature = "sim-observability")]
        let partial = match checkpoints.remove(&point_idx) {
            Some(ckpt) if ckpt.completed => {
                points.push(ckpt.result(eb_n0_db).recorded_by(config, base_seed));
                continue;
            }
            partial => partial.filter(|ckpt| ckpt.frames_completed > 0),
        };
        #[cfg(feature = "sim-observability")]
        let use_csv = partial.is_none();
        #[cfg(not(feature = "sim-observability"))]
        let use_csv = true;
        if let Some(stored) = stored_result(&existing, eb_n0_db).filter(|_| use_csv) {
            points.push(stored);
            continue;
        }

        // The per-SNR span gives heartbeat and snr_completed events their SNR fields.
        #[cfg(feature = "sim-observability")]
        let _snr_span_guard =
            snr_point_span(eb_n0_db, channel.es_n0_db(eb_n0_db, rate), config).entered();

        let ctx = SnrPointContext {
            eb_n0_db,
            rate,
            config,
            stream: PointStream::new(base_seed, eb_n0_db),
            progress_path: progress_path.as_deref(),
            #[cfg(feature = "sim-observability")]
            snr_index: point_idx,
            #[cfg(feature = "sim-observability")]
            config_hash: &config_hash,
            #[cfg(feature = "sim-observability")]
            heartbeat_every_frames: config.heartbeat_every_frames,
            #[cfg(feature = "sim-observability")]
            partial: partial.as_ref(),
        };
        let (result, elapsed) = simulate_single_point(encoder, channel, &ctx, &mut decode_frame)?;
        let result = result.recorded_by(config, base_seed);

        #[cfg(feature = "sim-observability")]
        {
            save_completed_point(config, &config_hash, point_idx, &result)?;
            log_snr_completed(point_idx, &result, elapsed);
        }
        if let Some(path) = &progress_path {
            if let Err(e) = append_point_complete_jsonl(path, &result, elapsed) {
                warn_progress_write(path, &e);
            }
        }
        // JSON output is written once at the end of the sweep.
        if let Some(path) = config.csv_path() {
            result.append_csv_row_unchecked(path);
        }
        points.push(result);
    }

    #[cfg(feature = "sim-observability")]
    check_interrupt(config)?;
    let results = SimulationResults { points };
    if let Some(ref path) = config.output_path {
        results.write_to(path);
    }
    Ok(results)
}

fn decode_iterative_frame<D: IterativeSoftDecoder>(
    decoder: &mut D,
    llrs: &[Llr],
    max_iterations: usize,
) -> DecoderResult {
    decoder.reset();
    let mut result = decoder.decode_iterative(llrs, max_iterations);
    result.decoded_bits = decoder.iterative_decoded_message(result.decoded_bits);
    result
}

impl SimulationRunner {
    /// Coded sweep with an immutable [`SoftDecoder`]: per SNR point, frames
    /// are encoded, sent through `channel` and decoded until
    /// `config.min_errors` frame errors or `config.max_frames` frames.
    ///
    /// BER counts differences in the encoder's `k` message bits. A frame
    /// error is any such difference. A codeword-output decoder provides its
    /// message projection through [`SoftDecoder::soft_decoded_message`].
    /// Resume CSVs and checkpoints only with the same message projection:
    /// saved counters contain no decisions from which to recompute errors.
    /// Start a fresh run when earlier results counted full codewords against
    /// messages, since those aggregates already include the length mismatch.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// An incompatible [`SimulationConfig::output_path`] header returns
    /// [`SimulationError::IncompatibleCsv`]. A CSV with rows of another
    /// [`SimulationConfig::link`] returns [`SimulationError::IdentityMismatch`],
    /// and a configuration without a link [`SimulationError::MissingIdentity`].
    ///
    /// # Panics
    ///
    /// Panics if the projected word has a length other than `k`, if
    /// `output_path` is set and the file cannot be written, or under the
    /// conditions stated at [`SimulationConfig::output_path`].
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_coding::simulation::{SimulationRunner, BpskAwgnChannel, SimulationConfig};
    /// use gf2_coding::osd::{GeneratorMatrixOsdDecoder, OsdConfig};
    /// use gf2_coding::linear::LinearBlockCode;
    ///
    /// let code = LinearBlockCode::hamming(3);
    /// let decoder = GeneratorMatrixOsdDecoder::new(code.clone(), OsdConfig::new(1)).unwrap();
    /// let channel = BpskAwgnChannel;
    /// let mut config = SimulationConfig::quick_test();
    /// config.eb_n0_points_db = vec![gf2_coding::EbN0Db(6.0)];
    /// config.max_frames = 50;
    /// let results = SimulationRunner::run_coded(&code, &decoder, &channel, &config).unwrap();
    /// assert_eq!(results.points.len(), 1);
    /// ```
    ///
    /// # Complexity
    ///
    /// O(SNR_points * max_frames * (encode_time + channel_time + decode_time)).
    pub fn run_coded<E, D, C>(
        encoder: &E,
        decoder: &D,
        channel: &C,
        config: &SimulationConfig,
    ) -> Result<SimulationResults, SimulationError>
    where
        E: BinaryBlockCode + BlockEncoder,
        D: SoftDecoder,
        C: ChannelModel,
    {
        run_sequential_sweep(encoder, channel, config, |llrs| {
            let mut result = decoder.decode_soft_with_result(llrs);
            result.decoded_bits = decoder.soft_decoded_message(result.decoded_bits);
            result
        })
    }

    /// [`run_coded`](Self::run_coded) for an [`IterativeSoftDecoder`], which
    /// is reset before each frame and run for at most
    /// `config.max_decoder_iterations` iterations. The message projection
    /// comes from [`IterativeSoftDecoder::iterative_decoded_message`].
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// An incompatible [`SimulationConfig::output_path`] header returns
    /// [`SimulationError::IncompatibleCsv`]. A CSV with rows of another
    /// [`SimulationConfig::link`] returns [`SimulationError::IdentityMismatch`],
    /// and a configuration without a link [`SimulationError::MissingIdentity`].
    ///
    /// # Panics
    ///
    /// As [`run_coded`](Self::run_coded).
    ///
    /// # Complexity
    ///
    /// O(SNR_points * max_frames * (encode_time + channel_time + decode_time)).
    pub fn run_coded_iterative<E, D, C>(
        encoder: &E,
        decoder: &mut D,
        channel: &C,
        config: &SimulationConfig,
    ) -> Result<SimulationResults, SimulationError>
    where
        E: BinaryBlockCode + BlockEncoder,
        D: IterativeSoftDecoder,
        C: ChannelModel,
    {
        let max_iter = config.max_decoder_iterations;
        run_sequential_sweep(encoder, channel, config, |llrs| {
            decode_iterative_frame(decoder, llrs, max_iter)
        })
    }

    /// Coded iterative sweep with one worker per SNR point: rayon threads with
    /// the `parallel` feature, sequential otherwise. `make_decoder` is called
    /// once per SNR point.
    ///
    /// With `sim-observability`, a checkpoint is written per completed SNR
    /// point and completed points are skipped on resume; a partial checkpoint
    /// restarts its point. `heartbeat_every_frames` is unused. Once
    /// [`SimulationConfig::interrupt`] is set, workers skip unstarted points.
    /// The sweep returns after running workers finish their points.
    ///
    /// Results are in the order of `config.eb_n0_points_db` and equal those of
    /// [`SimulationRunner::run_coded_iterative`] when a reset decoder decodes
    /// as a new one.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// An incompatible [`SimulationConfig::output_path`] header returns
    /// [`SimulationError::IncompatibleCsv`]. A CSV with rows of another
    /// [`SimulationConfig::link`] returns [`SimulationError::IdentityMismatch`],
    /// and a configuration without a link [`SimulationError::MissingIdentity`].
    ///
    /// # Panics
    ///
    /// As [`run_coded`](Self::run_coded).
    ///
    /// # Complexity
    ///
    /// O(SNR_points * max_frames * (encode_time + channel_time + decode_time))
    /// work.
    pub fn run_coded_iterative_parallel<E, D, F, C>(
        encoder: &E,
        make_decoder: F,
        channel: &C,
        config: &SimulationConfig,
    ) -> Result<SimulationResults, SimulationError>
    where
        E: BinaryBlockCode + BlockEncoder + Send + Sync,
        D: IterativeSoftDecoder,
        F: Fn() -> D + Send + Sync,
        C: ChannelModel + Send + Sync,
    {
        let n = encoder.n();
        let k = encoder.k();
        let rate = k as f64 / n as f64;
        let (base_seed, existing) = config.seed_and_stored_rows()?;
        #[cfg(feature = "sim-observability")]
        let (config_hash, mut checkpoints) = config.checkpoints(base_seed)?;
        #[cfg(feature = "sim-observability")]
        let _tracing_guard = setup_tracing_guard(config);
        #[cfg(feature = "sim-observability")]
        let _campaign_guard = start_campaign(&config_hash, base_seed);

        // Rayon workers re-enter the current thread-local Dispatch.
        #[cfg(feature = "sim-observability")]
        let worker_dispatch = tracing::dispatcher::get_default(|d| d.clone());

        let max_iter = config.max_decoder_iterations;
        let total_points = config.eb_n0_points_db.len();

        let csv_output = config.csv_path().map(Path::to_owned);
        let progress_path = config.output_path.as_ref().map(|p| progress_path_for(p));
        let worker_progress_path = progress_path.clone();

        let mut collector = ParallelResultCollector::new(total_points, csv_output, progress_path);
        let mut pending_points = Vec::new();
        for (idx, &db) in config.eb_n0_points_db.iter().enumerate() {
            #[cfg(feature = "sim-observability")]
            if let Some(point) = checkpoints
                .remove(&idx)
                .filter(|p| p.completed)
                .map(|p| p.result(db))
            {
                collector.record_resumed_point(idx, point.recorded_by(config, base_seed));
                continue;
            }
            if let Some(point) = stored_result(&existing, db) {
                #[cfg(feature = "sim-observability")]
                save_completed_point(config, &config_hash, idx, &point)?;
                collector.record_resumed_point(idx, point);
            } else {
                pending_points.push((idx, db));
            }
        }
        let collector = Mutex::new(collector);

        let simulate_and_record = |(idx, eb_n0_db)| -> Result<(), SimulationError> {
            // Workers that have not started skip their point; the flag is
            // checked again after all workers return.
            #[cfg(feature = "sim-observability")]
            if is_interrupted(config) {
                return Ok(());
            }

            // `set_default` is thread-local; skipped without a JSON subscriber.
            #[cfg(feature = "sim-observability")]
            let _dispatch_guard = (!worker_dispatch.is::<tracing::subscriber::NoSubscriber>())
                .then(|| tracing::dispatcher::set_default(&worker_dispatch));

            #[cfg(feature = "sim-observability")]
            let _snr_guard = snr_point_span(
                eb_n0_db,
                channel.es_n0_db(eb_n0_db, k as f64 / n as f64),
                config,
            )
            .entered();

            let mut decoder = make_decoder();
            let ctx = SnrPointContext {
                eb_n0_db,
                rate,
                config,
                stream: PointStream::new(base_seed, eb_n0_db),
                // Entries carry eb_n0_db so readers can demultiplex concurrent
                // SNR points.
                progress_path: worker_progress_path.as_deref(),
                #[cfg(feature = "sim-observability")]
                snr_index: idx,
                #[cfg(feature = "sim-observability")]
                config_hash: &config_hash,
                #[cfg(feature = "sim-observability")]
                heartbeat_every_frames: None,
                #[cfg(feature = "sim-observability")]
                partial: None,
            };

            let (result, point_elapsed) = simulate_single_point(encoder, channel, &ctx, |llrs| {
                decode_iterative_frame(&mut decoder, llrs, max_iter)
            })?;
            let result = result.recorded_by(config, base_seed);

            #[cfg(feature = "sim-observability")]
            {
                log_snr_completed(idx, &result, point_elapsed);
                save_completed_point(config, &config_hash, idx, &result)?;
            }

            let mut coll = collector
                .lock()
                .expect("ParallelResultCollector lock poisoned");
            coll.record_completed_point(idx, result, point_elapsed);
            Ok(())
        };

        #[cfg(feature = "parallel")]
        {
            use rayon::prelude::*;
            pending_points
                .into_par_iter()
                .try_for_each(simulate_and_record)?;
        }
        #[cfg(not(feature = "parallel"))]
        {
            pending_points
                .into_iter()
                .try_for_each(simulate_and_record)?;
        }

        #[cfg(feature = "sim-observability")]
        check_interrupt(config)?;

        let points = collector
            .into_inner()
            .expect("ParallelResultCollector Mutex poisoned")
            .into_results();

        let results = SimulationResults { points };
        // Final overwrite with a complete file; JSON has no incremental form.
        if let Some(ref path) = config.output_path {
            results.write_to(path);
        }
        Ok(results)
    }

    /// [`run_coded`](Self::run_coded) with a decode closure, for decoders
    /// outside the decoder traits (e.g.
    /// [`TurboDecoder`](crate::product::TurboDecoder)). The closure returns
    /// a result with the `k` decoded message bits. For a codeword-output
    /// decoder, apply the encoder's message projection inside the closure.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::Interrupted`] on [`SimulationConfig::interrupt`]
    /// or a checkpoint error as described by [`SimulationConfig::checkpoint_dir`].
    ///
    /// An incompatible [`SimulationConfig::output_path`] header returns
    /// [`SimulationError::IncompatibleCsv`]. A CSV with rows of another
    /// [`SimulationConfig::link`] returns [`SimulationError::IdentityMismatch`],
    /// and a configuration without a link [`SimulationError::MissingIdentity`].
    ///
    /// # Panics
    ///
    /// As [`run_coded`](Self::run_coded).
    ///
    /// # Complexity
    ///
    /// O(SNR_points * max_frames * (encode_time + channel_time + decode_time)).
    pub fn run_with_decoder<E, C, F>(
        encoder: &E,
        mut decode_fn: F,
        channel: &C,
        config: &SimulationConfig,
    ) -> Result<SimulationResults, SimulationError>
    where
        E: BinaryBlockCode + BlockEncoder,
        C: ChannelModel,
        F: FnMut(&[crate::llr::Llr]) -> DecoderResult,
    {
        run_sequential_sweep(encoder, channel, config, |llrs| decode_fn(llrs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::block::BlockCode;
    use rand::{rngs::StdRng, SeedableRng};

    fn link(decoder: &str) -> LinkIdentity {
        LinkIdentity::new(
            "mock".parse().unwrap(),
            "bpsk awgn".parse().unwrap(),
            decoder.parse().unwrap(),
        )
    }

    /// The quick test with a link, so that its results can resume.
    fn resumable_test() -> SimulationConfig {
        SimulationConfig {
            link: Some(link("mock scale=0.75")),
            ..SimulationConfig::quick_test()
        }
    }

    #[test]
    fn test_simulation_config_quick() {
        let config = SimulationConfig::quick_test();
        assert!(config.min_errors > 0);
        assert!(config.max_frames > config.min_errors);
        assert_eq!(config.max_decoder_iterations, 50);
        assert_eq!(config.rng_seed, Some(QUICK_TEST_SEED));
        assert!(config.output_path.is_none());
    }

    #[test]
    fn test_simulation_config_high_precision() {
        let config = SimulationConfig::high_precision();
        assert_eq!(config.min_errors, 1000);
        assert_eq!(config.eb_n0_points_db.len(), 11);
        assert_eq!(config.max_decoder_iterations, 100);
    }

    #[test]
    fn test_csv_export() {
        let results = SimulationResults {
            points: vec![SimulationResult {
                eb_n0_db: EbN0Db(3.0),
                ber: 0.01,
                bler: 0.05,
                avg_iterations: Some(12.5),
                avg_queries_per_bit: None,
                num_bits: 10000,
                num_bit_errors: 100,
                num_frames: 200,
                num_frame_errors: 10,
                rng_seed: None,
                link: None,
            }],
        };

        let csv = results.to_csv(true);
        assert!(csv.contains("eb_n0_db"), "CSV must contain header");
        assert!(csv.contains("bler"), "CSV header must contain bler");
        assert!(csv.contains("0.01"), "CSV must contain BER value");
        assert!(csv.contains("0.05"), "CSV must contain BLER value");
    }

    #[test]
    fn test_json_export_field_values() {
        let result = SimulationResult {
            eb_n0_db: EbN0Db(3.0),
            ber: 0.01,
            bler: 0.05,
            avg_iterations: Some(12.5),
            avg_queries_per_bit: None,
            num_bits: 10000,
            num_bit_errors: 100,
            num_frames: 200,
            num_frame_errors: 10,
            rng_seed: None,
            link: Some(link("nms alpha=0.75")),
        };

        let json = result.to_json();
        assert!(
            json.contains("\"eb_n0_db\":3"),
            "JSON must contain eb_n0_db:3, got: {json}"
        );
        assert!(
            json.contains("\"ber\":0.01"),
            "JSON must contain ber:0.01, got: {json}"
        );
        assert!(
            json.contains("\"bler\":0.05"),
            "JSON must contain bler:0.05, got: {json}"
        );
        assert!(
            json.contains("\"num_bits\":10000"),
            "JSON must contain num_bits:10000, got: {json}"
        );
        assert!(
            json.contains("\"num_bit_errors\":100"),
            "JSON must contain num_bit_errors:100, got: {json}"
        );
        assert!(
            json.contains("\"num_frames\":200"),
            "JSON must contain num_frames:200, got: {json}"
        );
        assert!(
            json.contains("\"num_frame_errors\":10"),
            "JSON must contain num_frame_errors:10, got: {json}"
        );
        assert!(
            json.contains("\"avg_iterations\":12.5"),
            "JSON must contain avg_iterations:12.5, got: {json}"
        );
        assert!(
            json.contains("\"avg_queries_per_bit\":null"),
            "JSON must contain avg_queries_per_bit:null, got: {json}"
        );
        assert!(
            json.contains("\"link\":\"code=mock;channel=bpsk awgn;decoder=nms alpha=0.75\""),
            "JSON must contain the link, got: {json}"
        );
    }

    #[test]
    fn test_json_results_array() {
        let results = SimulationResults {
            points: vec![
                SimulationResult {
                    eb_n0_db: EbN0Db(1.0),
                    ber: 0.1,
                    bler: 0.5,
                    avg_iterations: None,
                    avg_queries_per_bit: None,
                    num_bits: 100,
                    num_bit_errors: 10,
                    num_frames: 10,
                    num_frame_errors: 5,
                    rng_seed: None,
                    link: None,
                },
                SimulationResult {
                    eb_n0_db: EbN0Db(2.0),
                    ber: 0.05,
                    bler: 0.3,
                    avg_iterations: None,
                    avg_queries_per_bit: None,
                    num_bits: 200,
                    num_bit_errors: 10,
                    num_frames: 20,
                    num_frame_errors: 6,
                    rng_seed: None,
                    link: None,
                },
            ],
        };

        let json = results.to_json();
        assert!(json.starts_with('['), "JSON array must start with [");
        assert!(json.ends_with(']'), "JSON array must end with ]");
        assert!(
            json.contains("\"eb_n0_db\":1"),
            "JSON must contain first point"
        );
        assert!(
            json.contains("\"eb_n0_db\":2"),
            "JSON must contain second point"
        );
    }

    #[test]
    fn test_count_bit_errors_identical() {
        let a = BitVec::from_bytes_le(&[0b10110011]);
        let b = BitVec::from_bytes_le(&[0b10110011]);
        assert_eq!(count_bit_errors(&a, &b), 0);
    }

    #[test]
    fn test_count_bit_errors_all_different() {
        let a = BitVec::from_bytes_le(&[0b00000000]);
        let b = BitVec::from_bytes_le(&[0b11111111]);
        assert_eq!(count_bit_errors(&a, &b), 8);
    }

    #[test]
    fn test_count_bit_errors_length_mismatch() {
        let mut a = BitVec::new();
        a.push_bit(false);
        a.push_bit(true);
        a.push_bit(false);

        let mut b = BitVec::new();
        b.push_bit(false);
        // b is shorter: the 2 missing bits count as errors
        assert_eq!(count_bit_errors(&a, &b), 2);
    }

    #[test]
    fn test_output_path_csv() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("results.csv");

        let results = SimulationResults {
            points: vec![SimulationResult {
                eb_n0_db: EbN0Db(5.0),
                ber: 0.001,
                bler: 0.01,
                avg_iterations: Some(8.0),
                avg_queries_per_bit: Some(2.5),
                num_bits: 50000,
                num_bit_errors: 50,
                num_frames: 5000,
                num_frame_errors: 50,
                rng_seed: None,
                link: None,
            }],
        };
        results.write_to(&path);

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("eb_n0_db"), "CSV file must have header");
        assert!(content.contains("0.001"), "CSV must contain BER value");
    }

    #[test]
    fn test_output_path_json() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("results.json");

        let results = SimulationResults {
            points: vec![SimulationResult {
                eb_n0_db: EbN0Db(5.0),
                ber: 0.001,
                bler: 0.01,
                avg_iterations: None,
                avg_queries_per_bit: None,
                num_bits: 50000,
                num_bit_errors: 50,
                num_frames: 5000,
                num_frame_errors: 50,
                rng_seed: None,
                link: None,
            }],
        };
        results.write_to(&path);

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with('['), "JSON file must start with [");
        assert!(
            content.contains("\"ber\":0.001"),
            "JSON must contain ber:0.001"
        );
    }

    /// Encodes [m0, m1] -> [m0, m0, m1, m1].
    struct MockEncoder;

    impl crate::traits::block::BlockCode for MockEncoder {
        type Symbol = gf2_core::gfp::Fp<2>;
        type Symbols = BitVec;

        fn symbol_zero(&self) -> Self::Symbol {
            gf2_core::gfp::Fp::new(0)
        }

        fn k(&self) -> usize {
            2
        }

        fn n(&self) -> usize {
            4
        }
    }

    impl BlockEncoder for MockEncoder {
        fn encode_into(
            &self,
            message: &BitVec,
            codeword: &mut BitVec,
        ) -> Result<(), crate::CodeError> {
            use crate::traits::block::validate_length;
            validate_length(self.k(), message.len())?;
            validate_length(self.n(), codeword.len())?;
            for i in 0..2 {
                let bit = message.get(i);
                codeword.set(2 * i, bit);
                codeword.set(2 * i + 1, bit);
            }
            Ok(())
        }
    }

    /// Decides each message bit from the LLR sum of its repeated pair.
    struct MockSoftDecoder;

    impl SoftDecoder for MockSoftDecoder {
        fn k(&self) -> usize {
            2
        }
        fn n(&self) -> usize {
            4
        }
        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            assert_eq!(llrs.len(), 4);
            let mut result = BitVec::with_capacity(2);
            for pair in 0..2 {
                let combined = llrs[2 * pair].value() + llrs[2 * pair + 1].value();
                result.push_bit(combined < 0.0);
            }
            result
        }
    }

    struct MockIterativeDecoder {
        last_iterations: usize,
    }

    impl SoftDecoder for MockIterativeDecoder {
        fn k(&self) -> usize {
            2
        }
        fn n(&self) -> usize {
            4
        }
        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            assert_eq!(llrs.len(), 4);
            let mut result = BitVec::with_capacity(2);
            for pair in 0..2 {
                let combined = llrs[2 * pair].value() + llrs[2 * pair + 1].value();
                result.push_bit(combined < 0.0);
            }
            result
        }
    }

    impl IterativeSoftDecoder for MockIterativeDecoder {
        fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
            let decoded = self.decode_soft(llrs);
            let iters = max_iterations.min(3);
            self.last_iterations = iters;
            DecoderResult::new(decoded, iters, true, true)
        }

        fn last_iteration_count(&self) -> usize {
            self.last_iterations
        }

        fn reset(&mut self) {
            self.last_iterations = 0;
        }
    }

    struct CodewordDecoder;

    impl SoftDecoder for CodewordDecoder {
        fn k(&self) -> usize {
            MockEncoder.k()
        }
        fn n(&self) -> usize {
            MockEncoder.n()
        }
        fn soft_decoded_len(&self) -> usize {
            self.n()
        }
        fn soft_decoded_message(&self, decoded: BitVec) -> BitVec {
            let mut message = BitVec::with_capacity(self.k());
            for col in [0, 2] {
                message.push_bit(decoded.get(col));
            }
            message
        }
        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            let mut decoded = BitVec::with_capacity(llrs.len());
            for llr in llrs {
                decoded.push_bit(llr.hard_decision());
            }
            decoded
        }
    }

    impl IterativeSoftDecoder for CodewordDecoder {
        fn decode_iterative(&mut self, llrs: &[Llr], _: usize) -> DecoderResult {
            self.decode_soft_with_result(llrs)
        }
        fn iterative_decoded_len(&self) -> usize {
            self.n()
        }
        fn iterative_decoded_message(&self, decoded: BitVec) -> BitVec {
            self.soft_decoded_message(decoded)
        }
        fn last_iteration_count(&self) -> usize {
            1
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn coded_sweeps_compare_full_codewords() {
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(0.0), EbN0Db(1.0)];
        config.max_frames = 5;
        config.min_errors = 5;
        config.rng_seed = Some(42);
        for (flip_positions, message_errors) in [(vec![], 0), (vec![1, 3], 0), (vec![1, 2], 1)] {
            let channel = DeterministicChannel { flip_positions };
            for results in [
                SimulationRunner::run_coded(&MockEncoder, &CodewordDecoder, &channel, &config)
                    .unwrap(),
                SimulationRunner::run_coded_iterative(
                    &MockEncoder,
                    &mut CodewordDecoder,
                    &channel,
                    &config,
                )
                .unwrap(),
                SimulationRunner::run_coded_iterative_parallel(
                    &MockEncoder,
                    || CodewordDecoder,
                    &channel,
                    &config,
                )
                .unwrap(),
                SimulationRunner::run_with_decoder(
                    &MockEncoder,
                    |llrs| {
                        let word = CodewordDecoder.decode_soft(llrs);
                        DecoderResult::success(CodewordDecoder.soft_decoded_message(word))
                    },
                    &channel,
                    &config,
                )
                .unwrap(),
            ] {
                for point in results.points {
                    assert_eq!(point.num_bits, MockEncoder.k() * config.max_frames);
                    assert_eq!(point.num_bit_errors, message_errors * config.max_frames);
                    assert_eq!(
                        point.num_frame_errors,
                        usize::from(message_errors != 0) * config.max_frames
                    );
                }
            }
        }
    }

    #[test]
    fn ldpc_simulation_uses_the_encoders_information_positions() {
        use crate::ldpc::{LdpcCode, LdpcDecoder, LdpcEncoder};

        let code = LdpcCode::from_edges(2, 4, &[(0, 0), (0, 1), (1, 1), (1, 2)]);
        let decoder = LdpcDecoder::new(code.clone());
        let encoder = LdpcEncoder::new(code).unwrap();
        let channel = DeterministicChannel {
            flip_positions: vec![],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(0.0)];
        config.max_frames = 16;
        config.min_errors = 16;
        config.rng_seed = Some(42);
        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        let point = &results.points[0];
        assert_eq!(point.num_bits, encoder.k() * config.max_frames);
        assert_eq!(point.num_bit_errors, 0);
        assert_eq!(point.num_frame_errors, 0);
    }

    #[cfg(feature = "sim-observability")]
    #[test]
    fn codeword_decoder_checkpoint_resumes_message_counts() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = resumable_test();
        config.eb_n0_points_db = vec![EbN0Db(0.0)];
        config.max_frames = 4;
        config.min_errors = 4;
        config.rng_seed = Some(42);
        config.checkpoint_dir = Some(directory.path().to_owned());
        let channel = DeterministicChannel {
            flip_positions: vec![1, 2],
        };
        let first =
            SimulationRunner::run_coded(&MockEncoder, &CodewordDecoder, &channel, &config).unwrap();
        assert_eq!(first.points[0].num_bit_errors, 4);
        assert_eq!(first.points[0].num_bits, 8);
        let resumed =
            SimulationRunner::run_coded(&MockEncoder, &CodewordDecoder, &channel, &config).unwrap();
        assert_eq!(resumed.to_json(), first.to_json());
    }

    #[test]
    fn test_run_coded_basic() {
        let encoder = MockEncoder;
        let decoder = MockSoftDecoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 1000;

        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        assert_eq!(results.points.len(), 1);
        assert!(results.points[0].num_frames > 0);
        assert!((0.0..=1.0).contains(&results.points[0].ber));
        assert!((0.0..=1.0).contains(&results.points[0].bler));
    }

    #[test]
    fn test_run_coded_iterative_basic() {
        let encoder = MockEncoder;
        let mut decoder = MockIterativeDecoder { last_iterations: 0 };
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 1000;

        let results =
            SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config)
                .unwrap();
        assert_eq!(results.points.len(), 1);
        assert!(results.points[0].num_frames > 0);
        assert!(results.points[0].avg_iterations.is_some());
    }

    struct RngProbeChannel(Mutex<Vec<[u64; 4]>>);

    impl ChannelModel for RngProbeChannel {
        fn transmit_and_demodulate<R: Rng>(
            &self,
            bits: &BitVec,
            eb_n0_db: EbN0Db,
            rate: f64,
            rng: &mut R,
        ) -> Vec<Llr> {
            self.0.lock().unwrap().push(rng.gen());
            DeterministicChannel {
                flip_positions: vec![],
            }
            .transmit_and_demodulate(bits, eb_n0_db, rate, rng)
        }
    }

    #[test]
    fn test_parallel_runner_without_seed_draws_fresh_rng_stream() {
        let probe = |seed| {
            let channel = RngProbeChannel(Mutex::new(Vec::new()));
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(0.0)];
            config.max_frames = 1;
            config.rng_seed = seed;
            SimulationRunner::run_coded_iterative_parallel(
                &MockEncoder,
                || MockIterativeDecoder { last_iterations: 0 },
                &channel,
                &config,
            )
            .unwrap();
            let words = channel.0.into_inner().unwrap();
            assert_eq!(words.len(), 1);
            words[0]
        };
        let fixed = probe(Some(0xDEAD_BEEF));
        assert_eq!(fixed, probe(Some(0xDEAD_BEEF)));
        let first = probe(None);
        assert_ne!(first, fixed, "None must not select the fixed fallback seed");
        assert_ne!(first, probe(None), "None must draw a fresh stream per run");
    }

    #[test]
    fn test_run_coded_with_output_path() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("coded_results.csv");

        let encoder = MockEncoder;
        let decoder = MockSoftDecoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 500;
        config.output_path = Some(path.clone());

        let _results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        assert!(path.exists(), "Output file must be created");

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("eb_n0_db"), "CSV must have header");
    }

    #[test]
    fn test_run_coded_iterative_with_output_path() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("iter_results.json");

        let encoder = MockEncoder;
        let mut decoder = MockIterativeDecoder { last_iterations: 0 };
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 500;
        config.output_path = Some(path.clone());

        let _results =
            SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config)
                .unwrap();
        assert!(path.exists(), "Output file must be created");

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with('['), "JSON file must start with [");
    }

    #[test]
    fn test_run_coded_iterative_parallel_with_output_path() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("par_results.csv");

        let encoder = MockEncoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 500;
        config.output_path = Some(path.clone());
        config.rng_seed = Some(99);

        let results = SimulationRunner::run_coded_iterative_parallel(
            &encoder,
            || MockIterativeDecoder { last_iterations: 0 },
            &channel,
            &config,
        )
        .unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 1 + results.points.len());
        assert!(content.starts_with("eb_n0_db"));
    }

    /// Returns LLR +10 for bit 0 and -10 for bit 1, sign-flipped at `flip_positions`.
    struct DeterministicChannel {
        flip_positions: Vec<usize>,
    }

    impl ChannelModel for DeterministicChannel {
        fn transmit_and_demodulate<R: Rng>(
            &self,
            bits: &BitVec,
            _eb_n0_db: EbN0Db,
            _rate: f64,
            _rng: &mut R,
        ) -> Vec<Llr> {
            (0..bits.len())
                .map(|i| {
                    let correct_llr = if bits.get(i) { -10.0 } else { 10.0 };
                    if self.flip_positions.contains(&i) {
                        Llr::new(-correct_llr)
                    } else {
                        Llr::new(correct_llr)
                    }
                })
                .collect()
        }
    }

    #[test]
    fn test_hand_calculated_deterministic_ber() {
        // Flipping positions 0 and 1 (both copies of m0) makes every frame
        // decode m0 wrong and m1 right: 1 bit error per k=2 message bits.
        let encoder = MockEncoder;
        let decoder = MockSoftDecoder;
        let channel = DeterministicChannel {
            flip_positions: vec![0, 1],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)]; // value doesn't matter for deterministic channel
        config.min_errors = 10;
        config.max_frames = 10;
        config.rng_seed = Some(12345);

        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        assert_eq!(results.points.len(), 1);

        let point = &results.points[0];
        assert_eq!(point.num_frames, 10, "Must have run exactly 10 frames");
        assert_eq!(
            point.num_bit_errors, 10,
            "Each frame has exactly 1 bit error, so 10 total"
        );
        assert_eq!(
            point.num_frame_errors, 10,
            "Every frame has at least 1 error"
        );
        assert_eq!(point.num_bits, 20, "10 frames * k=2 bits per frame");

        let expected_ber = 10.0 / 20.0;
        assert!(
            (point.ber - expected_ber).abs() < 1e-10,
            "BER must be exactly 0.5, got {}",
            point.ber
        );

        let expected_bler = 10.0 / 10.0;
        assert!(
            (point.bler - expected_bler).abs() < 1e-10,
            "BLER must be exactly 1.0, got {}",
            point.bler
        );
    }

    #[test]
    fn test_deterministic_no_errors() {
        let encoder = MockEncoder;
        let decoder = MockSoftDecoder;
        let channel = DeterministicChannel {
            flip_positions: vec![],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)];
        config.min_errors = 10;
        config.max_frames = 20;
        config.rng_seed = Some(42);

        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        let point = &results.points[0];

        assert_eq!(point.num_frames, 20, "Should hit max_frames with no errors");
        assert_eq!(
            point.num_bit_errors, 0,
            "No channel errors -> no bit errors"
        );
        assert_eq!(point.num_frame_errors, 0, "No frame errors");
        assert!((point.ber - 0.0).abs() < 1e-10, "BER must be 0.0");
        assert!((point.bler - 0.0).abs() < 1e-10, "BLER must be 0.0");
    }

    #[test]
    fn test_early_termination_at_min_errors() {
        let encoder = MockEncoder;
        let decoder = MockSoftDecoder;
        let channel = DeterministicChannel {
            flip_positions: vec![0, 1],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)];
        config.min_errors = 5;
        config.max_frames = 1000;
        config.rng_seed = Some(1);

        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        let point = &results.points[0];

        assert_eq!(
            point.num_frame_errors, 5,
            "Should stop at exactly min_errors frame errors"
        );
        assert_eq!(
            point.num_frames, 5,
            "Every frame has errors, so should stop at 5 frames"
        );
    }

    #[test]
    fn test_queries_tracking() {
        struct QueryTrackingDecoder;

        impl SoftDecoder for QueryTrackingDecoder {
            fn k(&self) -> usize {
                2
            }
            fn n(&self) -> usize {
                4
            }
            fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
                assert_eq!(llrs.len(), 4);
                let mut result = BitVec::with_capacity(2);
                for pair in 0..2 {
                    let combined = llrs[2 * pair].value() + llrs[2 * pair + 1].value();
                    result.push_bit(combined < 0.0);
                }
                result
            }
            fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
                let decoded = self.decode_soft(llrs);
                let mut r = DecoderResult::new(decoded, 1, true, true);
                r.queries = Some(42);
                r
            }
        }

        let encoder = MockEncoder;
        let decoder = QueryTrackingDecoder;
        let channel = DeterministicChannel {
            flip_positions: vec![],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)];
        config.min_errors = 1;
        config.max_frames = 5;
        config.rng_seed = Some(1);

        let results = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
        let point = &results.points[0];

        // 5 frames, each with 42 queries, k=2 bits per frame -> decoder_queries=210, total_bits=10
        // avg_queries_per_bit = 210 / 10 = 21.0
        assert!(
            point.avg_queries_per_bit.is_some(),
            "avg_queries_per_bit should be present"
        );
        let avg_q = point.avg_queries_per_bit.unwrap();
        assert!(
            (avg_q - 21.0).abs() < 1e-10,
            "avg_queries_per_bit should be 21.0, got {avg_q}"
        );
    }

    #[test]
    fn test_bpsk_awgn_channel_model() {
        let channel = BpskAwgnChannel;
        let bits = BitVec::from_bytes_le(&[0b10110001]);
        let mut rng = StdRng::seed_from_u64(42);
        let llrs = channel.transmit_and_demodulate(&bits, EbN0Db(10.0), 0.5, &mut rng);
        assert_eq!(llrs.len(), bits.len());
    }

    #[test]
    fn test_snr_accumulator_basic() {
        let mut acc = SnrAccumulator::new(EbN0Db(3.0), 10);
        acc.record_frame(2, 5, None);
        acc.record_frame(0, 3, None);
        acc.record_frame(1, 7, Some(100));

        assert_eq!(acc.total_frames, 3);
        assert_eq!(acc.total_bit_errors, 3);
        assert_eq!(acc.total_frame_errors, 2);
        assert_eq!(acc.total_bits, 30);
        assert_eq!(acc.total_iterations, 15);
        assert_eq!(acc.into_result().avg_queries_per_bit, None);
    }

    #[test]
    fn test_count_bit_errors_empty() {
        let a = BitVec::zeros(0);
        let b = BitVec::zeros(0);
        assert_eq!(count_bit_errors(&a, &b), 0);
    }

    #[test]
    fn test_count_bit_errors_single_bit() {
        let a = BitVec::zeros(1);
        let mut b = BitVec::zeros(1);
        assert_eq!(count_bit_errors(&a, &b), 0);
        b.set(0, true);
        assert_eq!(count_bit_errors(&a, &b), 1);
    }

    #[test]
    fn test_count_bit_errors_63_bits() {
        let a = BitVec::zeros(63);
        let mut b = BitVec::zeros(63);
        b.set(62, true);
        assert_eq!(count_bit_errors(&a, &b), 1);
    }

    #[test]
    fn test_count_bit_errors_64_bits() {
        let a = BitVec::zeros(64);
        let mut b = BitVec::zeros(64);
        b.set(0, true);
        b.set(63, true);
        assert_eq!(count_bit_errors(&a, &b), 2);
    }

    #[test]
    fn test_count_bit_errors_65_bits() {
        let a = BitVec::zeros(65);
        let mut b = BitVec::zeros(65);
        b.set(64, true);
        assert_eq!(count_bit_errors(&a, &b), 1);
    }

    #[test]
    fn test_incremental_csv_append() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("incremental.csv");

        let encoder = MockEncoder;
        let mut decoder = MockIterativeDecoder { last_iterations: 0 };
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(8.0), EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 1000;
        config.rng_seed = Some(42);
        config.output_path = Some(path.clone());

        let results =
            SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config)
                .unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert!(lines[0].contains("eb_n0_db"), "Header must be present");
        assert_eq!(lines.len(), 3, "CSV must have header + 2 data rows");
        assert_eq!(results.points.len(), 2);
    }

    #[test]
    fn test_resume_skips_completed_points() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let path = dir.join("resume.csv");

        let pre_result = SimulationResult {
            eb_n0_db: EbN0Db(8.0),
            ber: 0.01,
            bler: 0.05,
            avg_iterations: Some(3.0),
            avg_queries_per_bit: Some(1.5),
            num_bits: 2000,
            num_bit_errors: 20,
            num_frames: 1000,
            num_frame_errors: 50,
            rng_seed: Some(42),
            link: resumable_test().recorded_link(),
        };
        std::fs::write(
            &path,
            format!("{CSV_HEADER}\n{}\n", pre_result.to_csv_row()),
        )
        .unwrap();

        let encoder = MockEncoder;
        let mut decoder = MockIterativeDecoder { last_iterations: 0 };
        let channel = BpskAwgnChannel;
        let mut config = resumable_test();
        config.eb_n0_points_db = vec![EbN0Db(8.0), EbN0Db(10.0)];
        config.min_errors = 5; // pre_result has 50 >= 5, so 8.0 dB should be skipped
        config.max_frames = 1000;
        config.rng_seed = Some(42);
        config.output_path = Some(path.clone());

        let results =
            SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config)
                .unwrap();

        assert_eq!(results.points.len(), 2);
        assert_eq!(results.points[0].num_frame_errors, 50);
        assert!((results.points[0].eb_n0_db.0 - 8.0).abs() < 1e-10);
        assert!(results.points[1].num_frames > 0);
        assert!((results.points[1].eb_n0_db.0 - 10.0).abs() < 1e-10);
    }

    #[test]
    fn test_run_with_decoder_produces_same_results() {
        let encoder = MockEncoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(6.0)];
        config.min_errors = 5;
        config.max_frames = 500;
        config.rng_seed = Some(42);

        let mut decoder = MockIterativeDecoder { last_iterations: 0 };
        let results_trait =
            SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config)
                .unwrap();

        let results_closure = SimulationRunner::run_with_decoder(
            &encoder,
            |llrs| {
                assert_eq!(llrs.len(), 4);
                let mut result_bits = BitVec::with_capacity(2);
                for pair in 0..2 {
                    let combined = llrs[2 * pair].value() + llrs[2 * pair + 1].value();
                    result_bits.push_bit(combined < 0.0);
                }
                let iters = 3; // MockIterativeDecoder uses min(max_iter, 3)
                DecoderResult::new(result_bits, iters, true, true)
            },
            &channel,
            &config,
        )
        .unwrap();

        assert_eq!(results_trait.points.len(), 1);
        assert_eq!(results_closure.points.len(), 1);

        let pt = &results_trait.points[0];
        let pc = &results_closure.points[0];
        assert_eq!(pt.num_frames, pc.num_frames, "Frame counts must match");
        assert_eq!(
            pt.num_bit_errors, pc.num_bit_errors,
            "Bit error counts must match"
        );
        assert_eq!(
            pt.num_frame_errors, pc.num_frame_errors,
            "Frame error counts must match"
        );
    }

    #[test]
    fn test_from_csv_row_roundtrip() {
        let result = SimulationResult {
            eb_n0_db: EbN0Db(3.5),
            ber: 0.0123,
            bler: 0.0567,
            avg_iterations: Some(12.5),
            avg_queries_per_bit: Some(4.2),
            num_bits: 10000,
            num_bit_errors: 123,
            num_frames: 5000,
            num_frame_errors: 283,
            rng_seed: None,
            link: Some(link("nms alpha=0.75")),
        };

        let row = result.to_csv_row();
        let parsed = SimulationResult::from_csv_row(CSV_HEADER, &row).unwrap();

        assert!((parsed.eb_n0_db.0 - result.eb_n0_db.0).abs() < 1e-10);
        assert!((parsed.ber - result.ber).abs() < 1e-10);
        assert!((parsed.bler - result.bler).abs() < 1e-10);
        assert_eq!(parsed.num_bits, result.num_bits);
        assert_eq!(parsed.num_bit_errors, result.num_bit_errors);
        assert_eq!(parsed.num_frames, result.num_frames);
        assert_eq!(parsed.num_frame_errors, result.num_frame_errors);
        assert_eq!(parsed.link, result.link);
        assert!((parsed.avg_iterations.unwrap() - result.avg_iterations.unwrap()).abs() < 1e-10);
        assert!(
            (parsed.avg_queries_per_bit.unwrap() - result.avg_queries_per_bit.unwrap()).abs()
                < 1e-10
        );
    }

    #[test]
    fn test_from_csv_row_no_optional_fields() {
        let result = SimulationResult {
            eb_n0_db: EbN0Db(1.0),
            ber: 0.1,
            bler: 0.5,
            avg_iterations: None,
            avg_queries_per_bit: None,
            num_bits: 100,
            num_bit_errors: 10,
            num_frames: 10,
            num_frame_errors: 5,
            rng_seed: None,
            link: None,
        };

        let row = result.to_csv_row();
        let parsed = SimulationResult::from_csv_row(CSV_HEADER, &row).unwrap();
        assert!(parsed.avg_iterations.is_none());
        assert!(parsed.avg_queries_per_bit.is_none());
        assert!(parsed.link.is_none());
    }

    #[test]
    fn test_from_csv_row_bad_input() {
        assert!(SimulationResult::from_csv_row(CSV_HEADER, "").is_none());
        assert!(SimulationResult::from_csv_row(CSV_HEADER, "not,enough,fields").is_none());
        assert!(SimulationResult::from_csv_row(CSV_HEADER, "abc,def,ghi,1,2,3,4").is_none());
    }

    #[test]
    fn test_try_load_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        let results = load_csv_results(&dir.path().join("none.csv"), None, None).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_progress_path_derivation() {
        let csv_path = Path::new("/tmp/results.csv");
        let pp = progress_path_for(csv_path);
        assert_eq!(pp, PathBuf::from("/tmp/results.progress.jsonl"));
    }

    #[test]
    fn test_jsonl_progress_written() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let csv_path = dir.join("results.csv");
        let jsonl_path = dir.join("results.progress.jsonl");

        let encoder = MockEncoder;
        let channel = DeterministicChannel {
            flip_positions: vec![0, 1],
        };
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)];
        config.min_errors = 5;
        config.max_frames = 500;
        config.rng_seed = Some(42);
        config.output_path = Some(csv_path.clone());

        // The wall-clock threshold in should_write_progress keeps short runs
        // from writing entries, so they are written through the accumulator.
        let k = encoder.k();
        let n = encoder.n();
        let rate = k as f64 / n as f64;
        let mut rng = StdRng::seed_from_u64(42);
        let mut acc = SnrAccumulator::new(EbN0Db(5.0), k);

        while !acc.should_stop(config.min_errors, config.max_frames) {
            let message = BitVec::random(k, &mut rng);
            let codeword = encoder
                .encode(&message)
                .expect("a message of length k encodes");
            let llrs = channel.transmit_and_demodulate(&codeword, EbN0Db(5.0), rate, &mut rng);
            let decoded_bits = {
                let mut result = BitVec::with_capacity(2);
                for pair in 0..2 {
                    let combined = llrs[2 * pair].value() + llrs[2 * pair + 1].value();
                    result.push_bit(combined < 0.0);
                }
                result
            };
            let bit_errors = count_bit_errors(&message, &decoded_bits);
            acc.record_frame(bit_errors, 1, None);
        }

        acc.write_progress_entry(&jsonl_path);
        let sim_result = acc.into_result();
        append_point_complete_jsonl(&jsonl_path, &sim_result, Duration::ZERO).unwrap();

        assert!(jsonl_path.exists(), "JSONL progress file must exist");
        let content = std::fs::read_to_string(&jsonl_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert!(
            lines.len() >= 2,
            "JSONL must have at least 2 lines (progress + point_complete), got {}",
            lines.len()
        );

        let first_line = lines[0];
        assert!(
            first_line.contains("\"type\":\"progress\""),
            "First line must have type:progress, got: {first_line}"
        );
        assert!(
            first_line.contains("\"eb_n0_db\""),
            "Must contain eb_n0_db field"
        );
        assert!(
            first_line.contains("\"frames\""),
            "Must contain frames field"
        );
        assert!(
            first_line.contains("\"frame_errors\""),
            "Must contain frame_errors field"
        );
        assert!(
            first_line.contains("\"elapsed_s\""),
            "Must contain elapsed_s field"
        );
        assert!(
            first_line.contains("\"timestamp\""),
            "Must contain timestamp field"
        );

        let last_line = lines[lines.len() - 1];
        assert!(
            last_line.contains("\"type\":\"point_complete\""),
            "Last line must have type:point_complete, got: {last_line}"
        );
        assert!(
            last_line.contains("\"ber\""),
            "point_complete must contain ber"
        );
        assert!(
            last_line.contains("\"bler\""),
            "point_complete must contain bler"
        );
        assert!(
            last_line.contains("\"num_frames\""),
            "point_complete must contain num_frames"
        );

        if let Some(ts_start) = first_line.find("\"timestamp\":\"") {
            let after = &first_line[ts_start + 13..];
            if let Some(ts_end) = after.find('"') {
                let ts = &after[..ts_end];
                assert_eq!(
                    ts.len(),
                    19,
                    "Timestamp must be 19 chars (YYYY-MM-DDTHH:MM:SS), got: {ts}"
                );
                assert_eq!(
                    &ts[4..5],
                    "-",
                    "Timestamp must have dash at pos 4, got: {ts}"
                );
                assert_eq!(
                    &ts[10..11],
                    "T",
                    "Timestamp must have T at pos 10, got: {ts}"
                );
                assert_eq!(
                    &ts[13..14],
                    ":",
                    "Timestamp must have colon at pos 13, got: {ts}"
                );
            }
        }
    }

    #[test]
    fn test_iso8601_timestamp_format() {
        let ts = chrono_like_timestamp();
        assert_eq!(
            ts.len(),
            19,
            "Timestamp must be 19 chars (YYYY-MM-DDTHH:MM:SS), got: {ts}"
        );
        assert_eq!(&ts[4..5], "-", "Position 4 must be '-' in: {ts}");
        assert_eq!(&ts[7..8], "-", "Position 7 must be '-' in: {ts}");
        assert_eq!(&ts[10..11], "T", "Position 10 must be 'T' in: {ts}");
        assert_eq!(&ts[13..14], ":", "Position 13 must be ':' in: {ts}");
        assert_eq!(&ts[16..17], ":", "Position 16 must be ':' in: {ts}");
        let year: u32 = ts[..4].parse().expect("Year must be numeric");
        assert!(
            (2020..2100).contains(&year),
            "Year {year} is out of range in: {ts}"
        );
    }

    #[test]
    fn test_parallel_incremental_csv_append() {
        let tmpdir = tempfile::tempdir().unwrap();
        let dir = tmpdir.path();
        let csv_path = dir.join("par_incremental.csv");
        let jsonl_path = dir.join("par_incremental.progress.jsonl");

        let encoder = MockEncoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(6.0), EbN0Db(8.0), EbN0Db(10.0)];
        config.min_errors = 5;
        config.max_frames = 1000;
        config.rng_seed = Some(77);
        config.output_path = Some(csv_path.clone());

        let results = SimulationRunner::run_coded_iterative_parallel(
            &encoder,
            || MockIterativeDecoder { last_iterations: 0 },
            &channel,
            &config,
        )
        .unwrap();

        assert_eq!(results.points.len(), 3, "Must have 3 result points");

        let content = std::fs::read_to_string(&csv_path).unwrap();
        let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
        assert!(
            lines[0].contains("eb_n0_db"),
            "CSV header must be present, got: {}",
            lines[0]
        );
        assert_eq!(
            lines.len(),
            4,
            "CSV must have header + 3 data rows, got {} lines",
            lines.len()
        );

        assert!(
            jsonl_path.exists(),
            "JSONL progress file must exist at {}",
            jsonl_path.display()
        );
        let jsonl_content = std::fs::read_to_string(&jsonl_path).unwrap();
        let jsonl_lines: Vec<&str> = jsonl_content
            .lines()
            .filter(|l| l.contains("\"type\":\"point_complete\""))
            .collect();
        assert_eq!(
            jsonl_lines.len(),
            3,
            "JSONL must have 3 point_complete entries, got {}",
            jsonl_lines.len()
        );

        for &snr in &[6.0_f64, 8.0, 10.0] {
            let snr_str = format!("\"eb_n0_db\":{}", snr);
            assert!(
                jsonl_lines.iter().any(|l| l.contains(&snr_str)),
                "JSONL must have point_complete for {snr} dB"
            );
        }

        assert!(
            (results.points[0].eb_n0_db.0 - 6.0).abs() < 1e-10,
            "First point must be 6.0 dB"
        );
        assert!(
            (results.points[1].eb_n0_db.0 - 8.0).abs() < 1e-10,
            "Second point must be 8.0 dB"
        );
        assert!(
            (results.points[2].eb_n0_db.0 - 10.0).abs() < 1e-10,
            "Third point must be 10.0 dB"
        );
    }

    #[test]
    fn test_run_uncoded_ber_with_channel_matches_uncoded_ber_entry() {
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(5.0)];
        config.min_errors = 4096;
        config.max_frames = 4096;
        config.rng_seed = Some(0xC0FFEE_u64);

        let legacy = SimulationRunner::run_uncoded_ber(&config).unwrap();
        let channel = BpskAwgnChannel;
        let modem_path = SimulationRunner::run_uncoded_ber_with_channel(&channel, &config).unwrap();

        assert_eq!(legacy.len(), 1);
        assert_eq!(modem_path.len(), 1);

        // The convenience entry delegates to the same channel loop.
        let left = &legacy[0];
        let right = &modem_path[0];
        assert_eq!(left.num_bits, right.num_bits);
        assert_eq!(left.num_bit_errors, right.num_bit_errors);
        assert_eq!(left.ber.to_bits(), right.ber.to_bits());
    }

    /// The entry records the link it simulates, takes it from the caller as
    /// well, and refuses another before it writes anything.
    #[test]
    fn the_uncoded_bpsk_entry_knows_its_link() {
        let dir = tempfile::tempdir().unwrap();
        let own = LinkIdentity::uncoded((&BpskAwgnChannel).into());
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(2.0)];
        config.max_frames = 1_000;
        let recorded = own
            .clone()
            .with_max_iterations(config.max_decoder_iterations);
        for link in [None, Some(own), Some(recorded.clone())] {
            config.link = link;
            let points = SimulationRunner::run_uncoded_ber(&config).unwrap();
            assert_eq!(points[0].link.as_ref(), Some(&recorded));
        }

        config.link = Some(LinkIdentity::uncoded("qpsk awgn".parse().unwrap()));
        config.checkpoint_dir = Some(dir.path().join("checkpoints"));
        let error = SimulationRunner::run_uncoded_ber(&config).unwrap_err();
        assert!(
            matches!(&error, SimulationError::WrongLink { actual, .. } if **actual == recorded),
            "{error}"
        );
        let message = error.to_string();
        for text in ["channel=qpsk awgn", "channel=bpsk awgn"] {
            assert!(message.contains(text), "{message}");
        }
        assert!(!dir.path().join("checkpoints").exists());
    }

    /// Uncoded points stand alone in any list and order, and resumed from
    /// checkpoints of the other points.
    #[test]
    fn uncoded_points_stand_alone() {
        let run = |points: &[f64], dir: Option<&Path>| {
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = points.iter().copied().map(EbN0Db).collect();
            config.max_frames = 5_000;
            config.checkpoint_dir = dir.map(Path::to_owned);
            let results = SimulationRunner::run_uncoded_ber(&config).unwrap();
            results.iter().map(|r| r.to_csv_row()).collect::<Vec<_>>()
        };
        let full = run(&[0.0, 2.0, 4.0], None);
        assert_eq!(run(&[4.0, 0.0], None), [full[2].clone(), full[0].clone()]);
        assert_eq!(run(&[2.0], None), full[1..2]);
        #[cfg(feature = "sim-observability")]
        for lost in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(run(&[0.0, 2.0, 4.0], Some(dir.path())), full);
            std::fs::remove_file(checkpoint_path(dir.path(), lost)).unwrap();
            assert_eq!(run(&[0.0, 2.0, 4.0], Some(dir.path())), full);
        }
    }

    /// A row returns the bits of its Eb/N0 and its seed at any precision.
    #[test]
    fn csv_rows_round_trip_eb_n0_and_seed_exactly() {
        for db in [1.234_567_89, 0.1 + 0.2, 1.3f64.next_up(), -1.0 / 3.0, 1e-9] {
            let row = SimulationResult::from_coded_counts(EbN0Db(db), 8, 1, 2, 1, 2, Some(2))
                .recorded_by(&resumable_test(), u64::MAX)
                .to_csv_row();
            let parsed = SimulationResult::from_csv_row(CSV_HEADER, &row).unwrap();
            assert_eq!(parsed.eb_n0_db.0.to_bits(), db.to_bits(), "{row}");
            assert_eq!(parsed.rng_seed, Some(u64::MAX));
            assert_eq!(parsed.to_csv_row(), row);
        }
    }

    /// Without a seed each uncoded call draws its own, records it in every
    /// row, and the recorded seed replays the counts.
    #[test]
    fn uncoded_runs_without_a_seed_draw_and_record_fresh_seeds() {
        let run = |seed| {
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(0.0), EbN0Db(2.0)];
            config.max_frames = 5_000;
            config.rng_seed = seed;
            SimulationRunner::run_uncoded_ber(&config).unwrap()
        };
        let first = run(None);
        let seed = first[0].rng_seed.unwrap();
        assert_eq!(first[1].rng_seed, Some(seed));
        assert_ne!(run(None)[0].rng_seed, Some(seed));
        let csv = |points: &[SimulationResult]| SimulationRunner::results_to_csv(points, true);
        assert_eq!(csv(&run(Some(seed))), csv(&first));
    }

    /// Stored rows are found by exact value: neighbors closer than 1e-6 dB
    /// stay apart, and a row at -0 serves the point at 0.
    #[test]
    fn stored_rows_are_found_by_exact_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stored.csv");
        let mut config = resumable_test();
        config.min_errors = 1;
        config.rng_seed = Some(42);
        let link = config.recorded_link().unwrap();
        let row = |db: &str, errors| format!("{db},0.5,1,20,{errors},10,10,,,42,{link}\n");
        let rows = row("1.30", 1) + &row("1.3000001", 2) + &row("-0", 3);
        std::fs::write(&path, format!("{CSV_HEADER}\n{rows}")).unwrap();
        config.output_path = Some(path);
        let (_, stored) = config.seed_and_stored_rows().unwrap();
        let errors = |db| stored_result(&stored, EbN0Db(db)).map(|r| r.num_bit_errors);
        assert_eq!(errors(1.3), Some(1));
        assert_eq!(errors(1.300_000_1), Some(2));
        assert_eq!(errors(1.3f64.next_up()), None);
        assert_eq!(errors(0.0), Some(3));
        let zero = stored_result(&stored, EbN0Db(0.0)).unwrap();
        assert!(zero.eb_n0_db.0.is_sign_positive());
    }

    #[test]
    fn test_run_uncoded_ber_with_channel_supports_modem_adapter() {
        use crate::modem::{
            DemapMethod, GrayQamMapper, ModemChannelAdapter, ModemSpec, ReferenceSoftDemapper,
        };

        let mapper = GrayQamMapper::<f32>::from_preset_order(2).unwrap(); // BPSK
        let demap = ReferenceSoftDemapper::new(ModemSpec::<f32>::bpsk());
        let adapter = ModemChannelAdapter::new(mapper, demap, DemapMethod::ExactLogMap);

        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(3.0)];
        config.min_errors = 50;
        config.max_frames = 50_000;
        config.rng_seed = Some(0xA5A5_A5A5_u64);

        let results = SimulationRunner::run_uncoded_ber_with_channel(&adapter, &config).unwrap();

        assert_eq!(results.len(), 1);
        let r = &results[0];
        assert!(
            r.num_bits > 0,
            "modem-adapter uncoded sweep must transmit at least one batch of bits",
        );
        assert!(r.ber.is_finite(), "BER must be finite, got {}", r.ber);
        assert!(
            (0.0..=1.0).contains(&r.ber),
            "uncoded BER must lie in [0, 1], got {}",
            r.ber,
        );
    }

    /// `QpskRicianChannelModel::transmit_and_demodulate` asserts an even
    /// codeword length.
    #[test]
    fn test_run_uncoded_ber_with_channel_handles_ragged_tail_for_qpsk_rician() {
        use crate::fading::{QpskRicianChannelModel, RicianConfig};

        let channel = QpskRicianChannelModel::new(RicianConfig {
            k_factor: 2.0,
            coherence_block: 256,
            taps: 2,
        });
        assert_eq!(
            channel.batch_alignment(),
            2,
            "QpskRicianChannelModel must declare alignment 2"
        );

        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(3.0)];
        config.min_errors = 1;
        config.max_frames = 963; // intentionally not divisible by 2
        config.rng_seed = Some(0xFADE_CAFE_u64);

        let results = SimulationRunner::run_uncoded_ber_with_channel(&channel, &config).unwrap();
        assert_eq!(results.len(), 1);
        let r = &results[0];
        assert!(r.ber.is_finite());
        assert!(
            r.num_bits.is_multiple_of(2),
            "transmitted bits must stay aligned to the QPSK fading channel's 2-bit requirement"
        );
    }

    /// `ModemChannelAdapter::transmit_and_demodulate` requires
    /// `bits.len() % bits_per_symbol == 0`.
    #[test]
    fn test_run_uncoded_ber_with_channel_handles_ragged_tail_for_qpsk() {
        use crate::modem::{
            DemapMethod, GrayQamMapper, ModemChannelAdapter, ModemSpec, ReferenceSoftDemapper,
        };

        let mapper = GrayQamMapper::<f32>::from_preset_order(4).unwrap(); // QPSK
        let demap = ReferenceSoftDemapper::new(ModemSpec::<f32>::gray_square_qam(4).unwrap());
        let adapter = ModemChannelAdapter::new(mapper, demap, DemapMethod::ExactLogMap);
        assert_eq!(
            adapter.batch_alignment(),
            2,
            "QPSK adapter must require alignment 2"
        );

        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(3.0)];
        config.min_errors = 1; // terminate quickly
        config.max_frames = 963; // intentionally not divisible by 2
        config.rng_seed = Some(0xCAFE_F00D_u64);

        let results = SimulationRunner::run_uncoded_ber_with_channel(&adapter, &config).unwrap();
        assert_eq!(results.len(), 1);
        let r = &results[0];
        assert!(r.ber.is_finite());
        assert!(
            r.num_bits.is_multiple_of(2),
            "transmitted bits must stay aligned"
        );
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn prop_count_bit_errors_symmetric(len in 1usize..128) {
                let mut rng = rand::thread_rng();
                let a = BitVec::random(len, &mut rng);
                let b = BitVec::random(len, &mut rng);
                prop_assert_eq!(count_bit_errors(&a, &b), count_bit_errors(&b, &a));
            }

            #[test]
            fn prop_count_bit_errors_identical_is_zero(len in 1usize..128) {
                let mut rng = rand::thread_rng();
                let a = BitVec::random(len, &mut rng);
                prop_assert_eq!(count_bit_errors(&a, &a), 0);
            }

            #[test]
            fn prop_count_bit_errors_bounded(len in 1usize..128) {
                let mut rng = rand::thread_rng();
                let a = BitVec::random(len, &mut rng);
                let b = BitVec::random(len, &mut rng);
                prop_assert!(count_bit_errors(&a, &b) <= len);
            }


        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn test_run_coded_iterative_parallel_identical_across_worker_counts() {
        let encoder = MockEncoder;
        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![EbN0Db(0.0), EbN0Db(1.0), EbN0Db(2.0), EbN0Db(3.0)];
        config.min_errors = 5;
        config.max_frames = 200;
        config.rng_seed = Some(42);

        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    SimulationRunner::run_coded_iterative_parallel(
                        &encoder,
                        || MockIterativeDecoder { last_iterations: 0 },
                        &channel,
                        &config,
                    )
                    .unwrap()
                })
        };
        let reference = run(1).to_json();
        for threads in [2, 4] {
            assert_eq!(reference, run(threads).to_json(), "{threads} workers");
        }

        let run_codewords = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    SimulationRunner::run_coded_iterative_parallel(
                        &encoder,
                        || CodewordDecoder,
                        &channel,
                        &config,
                    )
                    .unwrap()
                    .to_json()
                })
        };
        assert_eq!(run_codewords(1), run_codewords(4));
    }

    #[cfg(feature = "sim-observability")]
    mod observability_tests {
        use super::*;

        /// Serializes the tests in this module that install a JSON subscriber:
        /// each registration rebuilds tracing-core's global callsite-interest
        /// cache, and this keeps those rebuilds out of another such test's
        /// emit window. Poisoning is tolerated so a panicking test does not
        /// cascade.
        static TRACING_SUBSCRIBER_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

        #[test]
        fn interrupt_flushes_the_exact_frame_prefix() {
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = SimulationConfig {
                eb_n0_points_db: vec![EbN0Db(1.0)],
                max_frames: 5,
                heartbeat_every_frames: Some(2),
                ..resumable_test()
            };
            let reference = RngProbeChannel(Mutex::new(Vec::new()));
            let expected =
                SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &reference, &cfg)
                    .unwrap();
            cfg.checkpoint_dir = Some(dir.path().to_owned());
            cfg.output_path = Some(dir.path().join("points.csv"));
            let observed = RngProbeChannel(Mutex::new(Vec::new()));
            let mut frames = 0;
            let run = SimulationRunner::run_with_decoder(
                &MockEncoder,
                |llrs| {
                    frames += 1;
                    if frames == 3 {
                        cfg.interrupt.store(true, Ordering::SeqCst);
                    }
                    MockSoftDecoder.decode_soft_with_result(llrs)
                },
                &observed,
                &cfg,
            );
            assert!(matches!(run, Err(SimulationError::Interrupted)));
            assert!(!cfg.output_path.as_ref().unwrap().exists());
            let (_, saved) = cfg.checkpoints(QUICK_TEST_SEED).unwrap();
            assert!(!saved[&0].completed);
            assert_eq!(saved[&0].frames_completed, 3);

            cfg.interrupt = Arc::default();
            let resumed =
                SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &observed, &cfg)
                    .unwrap();
            assert_eq!(
                observed.0.into_inner().unwrap(),
                reference.0.into_inner().unwrap()
            );
            assert_eq!(resumed.to_csv(true), expected.to_csv(true));
        }

        #[test]
        fn interrupt_drains_started_parallel_points_before_returning() {
            let run = || {
                let dir = tempfile::tempdir().unwrap();
                let mut cfg = SimulationConfig {
                    max_frames: 5,
                    heartbeat_every_frames: Some(1),
                    ..resumable_test()
                };
                let channel = DeterministicChannel {
                    flip_positions: vec![0, 1],
                };
                let decoder = || MockIterativeDecoder { last_iterations: 0 };
                let expected = SimulationRunner::run_coded_iterative(
                    &MockEncoder,
                    &mut decoder(),
                    &channel,
                    &cfg,
                )
                .unwrap();
                cfg.checkpoint_dir = Some(dir.path().to_owned());
                let admitted = std::sync::atomic::AtomicUsize::new(0);
                let result = SimulationRunner::run_coded_iterative_parallel(
                    &MockEncoder,
                    || {
                        cfg.interrupt.store(true, Ordering::SeqCst);
                        admitted.fetch_add(1, Ordering::SeqCst);
                        decoder()
                    },
                    &channel,
                    &cfg,
                );
                assert!(matches!(result, Err(SimulationError::Interrupted)));
                let (_, saved) = cfg.checkpoints(QUICK_TEST_SEED).unwrap();
                assert!((1..cfg.eb_n0_points_db.len()).contains(&saved.len()));
                assert_eq!(saved.len(), admitted.into_inner());
                for ckpt in saved.values() {
                    assert!(ckpt.completed);
                    assert_eq!(ckpt.frames_completed, cfg.max_frames);
                }
                cfg.interrupt = Arc::default();
                let remaining = std::sync::atomic::AtomicUsize::new(0);
                let resumed = SimulationRunner::run_coded_iterative_parallel(
                    &MockEncoder,
                    || {
                        remaining.fetch_add(1, Ordering::SeqCst);
                        decoder()
                    },
                    &channel,
                    &cfg,
                )
                .unwrap();
                assert_eq!(
                    saved.len() + remaining.into_inner(),
                    cfg.eb_n0_points_db.len()
                );
                assert_eq!(resumed.to_csv(true), expected.to_csv(true));
            };
            #[cfg(feature = "parallel")]
            rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .build()
                .unwrap()
                .install(run);
            #[cfg(not(feature = "parallel"))]
            run();
        }

        #[test]
        fn interrupt_does_not_mask_a_checkpoint_write_failure() {
            let dir = tempfile::tempdir().unwrap();
            let tmp = checkpoint_path(dir.path(), 0).with_extension("tmp");
            std::fs::create_dir(&tmp).unwrap();
            let config = SimulationConfig {
                checkpoint_dir: Some(dir.path().to_owned()),
                eb_n0_points_db: vec![EbN0Db(0.0)],
                max_frames: 5,
                heartbeat_every_frames: Some(4),
                ..resumable_test()
            };
            let channel = DeterministicChannel {
                flip_positions: vec![],
            };
            let result = SimulationRunner::run_with_decoder(
                &MockEncoder,
                |llrs| {
                    config.interrupt.store(true, Ordering::SeqCst);
                    MockSoftDecoder.decode_soft_with_result(llrs)
                },
                &channel,
                &config,
            );
            assert!(matches!(result, Err(SimulationError::Io { path, .. }) if path == tmp));
            assert!(!checkpoint_path(dir.path(), 0).exists());
        }

        #[test]
        fn every_sweep_refuses_a_bad_later_point_before_output() {
            let dir = tempfile::tempdir().unwrap();
            let config = SimulationConfig {
                checkpoint_dir: Some(dir.path().to_owned()),
                eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0)],
                tracing_log_path: Some(dir.path().join("trace.jsonl")),
                output_path: Some(dir.path().join("output.csv")),
                ..resumable_test()
            };
            let marker = config_hash_path(dir.path());
            let hash = compute_config_hash(&config, QUICK_TEST_SEED);
            let link = config.recorded_link().unwrap();
            std::fs::write(&marker, format!("{hash}\n{link}\n")).unwrap();
            let later = checkpoint_path(dir.path(), 1);
            std::fs::write(&later, "{").unwrap();
            let errors = [
                SimulationRunner::run_uncoded_ber_with_channel(&BpskAwgnChannel, &config)
                    .unwrap_err(),
                SimulationRunner::run_points(&config, |_, _, _| unreachable!()).unwrap_err(),
                SimulationRunner::run_with_decoder(
                    &MockEncoder,
                    |_| unreachable!(),
                    &BpskAwgnChannel,
                    &config,
                )
                .unwrap_err(),
                SimulationRunner::run_coded_iterative_parallel(
                    &MockEncoder,
                    || -> MockIterativeDecoder { unreachable!() },
                    &BpskAwgnChannel,
                    &config,
                )
                .unwrap_err(),
            ];
            for error in errors {
                assert!(
                    matches!(error, SimulationError::InvalidCheckpoint { path, .. } if path == later)
                );
            }
            assert!(!checkpoint_path(dir.path(), 0).exists());
            assert!(!config.tracing_log_path.as_ref().unwrap().exists());
            assert!(!config.output_path.as_ref().unwrap().exists());
        }

        #[test]
        fn test_checkpoint_skip_completed_points() {
            let tmpdir = tempfile::tempdir().unwrap();
            let ckpt_dir = tmpdir.path().join("ckpts");
            let csv_path = tmpdir.path().join("results.csv");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(6.0), EbN0Db(8.0)];
            config.min_errors = 5;
            config.max_frames = 50;
            config.rng_seed = Some(777);
            config.output_path = Some(csv_path.clone());
            config.checkpoint_dir = Some(ckpt_dir.clone());
            config.heartbeat_every_frames = None;

            let decoder = MockSoftDecoder;
            let results1 =
                SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();
            assert_eq!(results1.points.len(), 3);

            for i in 0..3 {
                let ckpt_file = ckpt_dir.join(format!("snr_{:04}.json", i));
                assert!(
                    ckpt_file.exists(),
                    "Checkpoint file {i} must exist after first run"
                );
                let content = std::fs::read_to_string(&ckpt_file).unwrap();
                assert!(
                    content.contains("\"completed\": true"),
                    "Checkpoint {i} must be marked completed"
                );
            }

            let decoder2 = MockSoftDecoder;
            let results2 =
                SimulationRunner::run_coded(&encoder, &decoder2, &channel, &config).unwrap();
            assert_eq!(results2.points.len(), 3);

            for i in 0..3 {
                assert_eq!(
                    results1.points[i].num_frames, results2.points[i].num_frames,
                    "Frame counts must match on resume at SNR point {i}"
                );
                assert_eq!(
                    results1.points[i].num_frame_errors, results2.points[i].num_frame_errors,
                    "Error counts must match on resume at SNR point {i}"
                );
            }
        }

        #[test]
        fn test_config_mismatch_returns_error() {
            let tmpdir = tempfile::tempdir().unwrap();
            let ckpt_dir = tmpdir.path().join("ckpts");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(42);
            config.checkpoint_dir = Some(ckpt_dir.clone());

            let decoder = MockSoftDecoder;
            let _ = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();

            // `min_errors` is part of the config hash.
            let mut config2 = config.clone();
            config2.min_errors = 99;

            let decoder2 = MockSoftDecoder;
            assert!(matches!(
                SimulationRunner::run_coded(&encoder, &decoder2, &channel, &config2),
                Err(SimulationError::ConfigHashMismatch { .. })
            ));
        }

        #[test]
        fn test_malformed_point_hash_returns_error() {
            let tmpdir = tempfile::tempdir().unwrap();
            let ckpt_dir = tmpdir.path().join("ckpts");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(42);
            config.checkpoint_dir = Some(ckpt_dir.clone());

            let decoder = MockSoftDecoder;
            let _ = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();

            let ckpt_file = ckpt_dir.join("snr_0000.json");
            assert!(
                ckpt_file.exists(),
                "checkpoint must be written after first run"
            );

            let content = std::fs::read_to_string(&ckpt_file).unwrap();
            let tampered = content.replace("blake3:", "blake3:aaaa_tampered_");
            assert_ne!(content, tampered, "tampering must change the file content");
            std::fs::write(&ckpt_file, tampered).unwrap();

            let decoder2 = MockSoftDecoder;
            assert!(matches!(
                SimulationRunner::run_coded(&encoder, &decoder2, &channel, &config),
                Err(SimulationError::InvalidCheckpoint { .. })
            ));
        }

        /// `DeterministicChannel` gives one frame error per frame, so
        /// `min_errors = 5` runs exactly 5 frames and cadence 2 fires after
        /// frames 2 and 4.
        #[test]
        fn test_heartbeat_cadence() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("trace.jsonl");
            let ckpt_dir = tmpdir.path().join("ckpts");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1], // always 1 frame error per frame
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(5.0)];
            config.min_errors = 5; // stops at exactly 5 frames
            config.max_frames = 50;
            config.rng_seed = Some(123);
            config.tracing_log_path = Some(tlog.clone());
            config.checkpoint_dir = Some(ckpt_dir.clone());
            config.heartbeat_every_frames = Some(2);

            let decoder = MockSoftDecoder;
            let _ = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();

            let content = std::fs::read_to_string(&tlog).unwrap();
            let heartbeats: Vec<serde_json::Value> = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    serde_json::from_str::<serde_json::Value>(l).unwrap_or_else(|e| {
                        panic!("tracing line is not valid JSON: {e}\nline: {l}")
                    })
                })
                .filter(|obj| obj["fields"]["event_type"] == "heartbeat")
                .collect();

            assert_eq!(
                heartbeats.len(),
                2,
                "expected exactly 2 heartbeat events (cadence=2, min_errors=5), got {}",
                heartbeats.len()
            );

            // Required fields under "fields" in the tracing-subscriber JSON layer.
            for (i, hb) in heartbeats.iter().enumerate() {
                let fields = &hb["fields"];
                assert!(
                    !fields["frames_completed"].is_null(),
                    "heartbeat[{i}] missing fields.frames_completed"
                );
                assert!(
                    !fields["errors_so_far"].is_null(),
                    "heartbeat[{i}] missing fields.errors_so_far"
                );
                assert!(
                    !fields["elapsed_seconds"].is_null(),
                    "heartbeat[{i}] missing fields.elapsed_seconds"
                );
                assert!(
                    !fields["snr_index"].is_null(),
                    "heartbeat[{i}] missing fields.snr_index"
                );
                assert!(
                    !fields["eb_n0_db"].is_null(),
                    "heartbeat[{i}] missing fields.eb_n0_db"
                );
            }
        }

        /// The `es_n0_db` of every `snr_point` span seen in the JSON log's
        /// `span` objects, one entry per distinct SNR point.
        fn snr_point_es_n0_db(log: &std::path::Path) -> Vec<(f64, Option<f64>)> {
            let mut seen: Vec<(f64, Option<f64>)> = Vec::new();
            for line in std::fs::read_to_string(log).unwrap().lines() {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                let span = &v["span"];
                if span["name"] != "snr_point" {
                    continue;
                }
                let entry = (
                    span["eb_n0_db"].as_f64().unwrap(),
                    span["es_n0_db"].as_f64(),
                );
                if !seen.contains(&entry) {
                    seen.push(entry);
                }
            }
            seen
        }

        fn qpsk_adapter() -> crate::modem::ModemChannelAdapter<
            crate::modem::GrayQamMapper<f32>,
            crate::modem::ReferenceSoftDemapper<f32>,
        > {
            crate::modem::ModemChannelAdapter::new(
                crate::modem::GrayQamMapper::<f32>::from_preset_order(4).unwrap(),
                crate::modem::ReferenceSoftDemapper::new(
                    crate::modem::ModemSpec::<f32>::gray_square_qam(4).unwrap(),
                ),
                DemapMethod::ExactLogMap,
            )
        }

        /// Es/N0 = Eb/N0 + 10 log10(m R) with m = 2 for QPSK.
        fn assert_qpsk_es_n0(seen: &[(f64, Option<f64>)], rate: f64) {
            assert_eq!(seen.len(), 1, "one snr_point span expected: {seen:?}");
            let (eb, es) = seen[0];
            let expected = eb + 10.0 * (2.0 * rate).log10();
            let es = es.expect("snr_point span of a QPSK channel must carry es_n0_db");
            assert!((es - expected).abs() < 1e-9, "es_n0_db {es} != {expected}");
        }

        #[test]
        fn test_snr_point_span_reports_channel_es_n0_uncoded() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("trace.jsonl");
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0)];
            config.min_errors = 1;
            config.max_frames = 960;
            config.tracing_log_path = Some(tlog.clone());

            SimulationRunner::run_uncoded_ber_with_channel(&qpsk_adapter(), &config).unwrap();

            assert_qpsk_es_n0(&snr_point_es_n0_db(&tlog), 1.0);
        }

        #[test]
        fn test_snr_point_span_reports_channel_es_n0_coded() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("trace.jsonl");
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.tracing_log_path = Some(tlog.clone());

            // MockEncoder: k = 2, n = 4, rate 1/2.
            let _ = SimulationRunner::run_coded(
                &MockEncoder,
                &MockSoftDecoder,
                &qpsk_adapter(),
                &config,
            )
            .unwrap();

            assert_qpsk_es_n0(&snr_point_es_n0_db(&tlog), 0.5);
        }

        /// A channel that does not state its Es/N0 leaves the field out.
        #[test]
        fn test_snr_point_span_omits_unknown_es_n0() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("trace.jsonl");
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.tracing_log_path = Some(tlog.clone());

            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let _ = SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &channel, &config)
                .unwrap();

            assert_eq!(snr_point_es_n0_db(&tlog), vec![(4.0, None)]);
        }

        #[test]
        fn test_tracing_log_valid_jsonl() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("trace.jsonl");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(6.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(55);
            config.tracing_log_path = Some(tlog.clone());
            config.heartbeat_every_frames = Some(5);

            let decoder = MockSoftDecoder;
            let _ = SimulationRunner::run_coded(&encoder, &decoder, &channel, &config).unwrap();

            let content = std::fs::read_to_string(&tlog).unwrap();

            let objects: Vec<serde_json::Value> = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .enumerate()
                .map(|(i, line)| {
                    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| {
                        panic!("line {i} is not valid JSON: {e}\nline: {line}")
                    });
                    assert!(
                        v.is_object(),
                        "line {i} parsed as JSON but is not an object: {v}"
                    );
                    v
                })
                .collect();

            // The tracing-subscriber JSON formatter omits the callsite name;
            // the explicit `event_type` field tells events apart.
            let campaign_starts: Vec<&serde_json::Value> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "campaign_start")
                .collect();
            let snr_completeds: Vec<&serde_json::Value> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "snr_completed")
                .collect();

            assert_eq!(
                campaign_starts.len(),
                1,
                "must have exactly 1 campaign_start"
            );
            assert_eq!(
                snr_completeds.len(),
                2,
                "must have exactly 2 snr_completed events (one per SNR point)"
            );

            let cs = campaign_starts[0]["fields"]
                .as_object()
                .unwrap_or_else(|| panic!("campaign_start event has no 'fields' object"));
            assert!(
                cs.contains_key("config_hash"),
                "campaign_start missing fields.config_hash"
            );
            assert!(
                cs.contains_key("run_uuid"),
                "campaign_start missing fields.run_uuid"
            );
            assert!(
                cs.contains_key("seed"),
                "campaign_start missing fields.seed"
            );

            for (i, sc) in snr_completeds.iter().enumerate() {
                let f = sc["fields"]
                    .as_object()
                    .unwrap_or_else(|| panic!("snr_completed[{i}] has no 'fields' object"));
                for key in &["eb_n0_db", "fer", "ber", "mean_iters"] {
                    assert!(
                        f.contains_key(*key),
                        "snr_completed[{i}] missing fields.{key}"
                    );
                }
            }
        }

        #[test]
        fn test_config_hash_stability() {
            let config = SimulationConfig::quick_test();
            let h1 = compute_config_hash(&config, 42);
            let h2 = compute_config_hash(&config, 42);
            assert_eq!(h1, h2, "Same config must produce same hash");
            assert!(
                h1.to_string().starts_with("blake3:"),
                "Hash must have blake3: prefix"
            );

            let mut config2 = config.clone();
            config2.min_errors += 1;
            let h3 = compute_config_hash(&config2, 42);
            assert_ne!(h1, h3, "Different config must produce different hash");
            assert_ne!(h1, compute_config_hash(&config, 43), "The seed is hashed");
            let linked = |decoder| {
                let mut config = config.clone();
                config.link = Some(link(decoder));
                compute_config_hash(&config, 42)
            };
            assert_ne!(h1, linked("a"), "The link is hashed");
            assert_ne!(linked("a"), linked("b"));
        }

        #[test]
        fn generated_coded_seed_replays_trace_and_checkpoint_identity() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for parallel in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let mut cfg = resumable_test();
                cfg.eb_n0_points_db = vec![EbN0Db(1.0), EbN0Db(2.0)];
                cfg.max_frames = 3;
                cfg.rng_seed = None;
                cfg.tracing_log_path = Some(dir.path().join("trace.jsonl"));
                let checkpoints = dir.path().join("first");
                cfg.checkpoint_dir = Some(checkpoints.clone());
                let run = |cfg: &SimulationConfig| {
                    let channel = RngProbeChannel(Mutex::new(Vec::new()));
                    let results = if parallel {
                        SimulationRunner::run_coded_iterative_parallel(
                            &MockEncoder,
                            || MockIterativeDecoder { last_iterations: 0 },
                            &channel,
                            cfg,
                        )
                        .unwrap()
                    } else {
                        SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &channel, cfg)
                            .unwrap()
                    };
                    let mut words = channel.0.into_inner().unwrap();
                    words.sort_unstable();
                    (results.to_csv(true), words)
                };
                let (first, words) = run(&cfg);
                assert_eq!(words.len(), 6);
                let log = std::fs::read_to_string(cfg.tracing_log_path.as_ref().unwrap()).unwrap();
                let start = log
                    .lines()
                    .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                    .find(|v| v["fields"]["event_type"] == "campaign_start")
                    .unwrap();
                let seed = start["fields"]["seed"].as_u64().unwrap();
                cfg.rng_seed = Some(seed);
                cfg.checkpoint_dir = Some(dir.path().join("replay"));
                assert_eq!(run(&cfg), (first.clone(), words));
                cfg.checkpoint_dir = Some(checkpoints);
                assert_eq!(run(&cfg), (first, Vec::new()));
            }
        }

        /// The hash without a scheme tag identifies checkpoints whose points
        /// drew from streams of their list index.
        #[test]
        fn checkpoints_of_an_untagged_stream_scheme_are_refused_unchanged() {
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = resumable_test();
            cfg.checkpoint_dir = Some(dir.path().join("ckpts"));
            cfg.eb_n0_points_db = vec![EbN0Db(0.0)];
            cfg.max_frames = 1;
            let run = |cfg: &SimulationConfig| {
                SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &BpskAwgnChannel, cfg)
            };
            run(&cfg).unwrap();
            let ckpts = cfg.checkpoint_dir.as_ref().unwrap();
            let marker = config_hash_path(ckpts);
            let point = checkpoint_path(ckpts, 0);
            let recorded = std::fs::read_to_string(&marker).unwrap();
            let current = recorded.lines().next().unwrap();
            let mut hasher = blake3::Hasher::new();
            hasher.update(&1u64.to_le_bytes());
            hasher.update(&0f64.to_le_bytes());
            for limit in [cfg.min_errors, cfg.max_frames, cfg.max_decoder_iterations] {
                hasher.update(&(limit as u64).to_le_bytes());
            }
            hasher.update(&[1]);
            hasher.update(&QUICK_TEST_SEED.to_le_bytes());
            let untagged = format!("blake3:{}", hasher.finalize().to_hex());
            let stored = std::fs::read_to_string(&point)
                .unwrap()
                .replace(current, &untagged);
            let untagged = recorded.replace(current, &untagged);
            std::fs::write(&point, &stored).unwrap();
            std::fs::write(&marker, &untagged).unwrap();
            cfg.tracing_log_path = Some(dir.path().join("trace.jsonl"));
            assert!(matches!(
                run(&cfg),
                Err(SimulationError::ConfigHashMismatch { .. })
            ));
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), untagged);
            assert_eq!(std::fs::read_to_string(&point).unwrap(), stored);
            assert!(!cfg.tracing_log_path.as_ref().unwrap().exists());

            std::fs::remove_file(&marker).unwrap();
            assert!(matches!(
                run(&cfg),
                Err(SimulationError::ConfigHashMismatch { .. })
            ));
            assert!(!marker.exists());
            assert_eq!(std::fs::read_to_string(&point).unwrap(), stored);
        }

        #[test]
        fn parallel_promotion_preserves_csv_query_availability() {
            for queries in [None, Some(0), Some(10)] {
                let dir = tempfile::tempdir().unwrap();
                let mut config = SimulationConfig {
                    eb_n0_points_db: vec![EbN0Db(3.0)],
                    output_path: Some(dir.path().join("curve.csv")),
                    max_frames: 2,
                    ..resumable_test()
                };
                let original = SimulationRunner::run_points(&config, |_, db, _| {
                    SimulationResult::from_coded_counts(db, 4, 1, 2, 1, 6, queries)
                })
                .unwrap();
                config.checkpoint_dir = Some(dir.path().to_owned());
                let resume = || {
                    SimulationRunner::run_coded_iterative_parallel(
                        &MockEncoder,
                        || -> MockIterativeDecoder { unreachable!() },
                        &BpskAwgnChannel,
                        &config,
                    )
                    .unwrap()
                };
                assert_eq!(resume().to_json(), original.to_json());
                std::fs::remove_file(config.output_path.as_ref().unwrap()).unwrap();
                assert_eq!(resume().to_json(), original.to_json());

                let progress = dir.path().join("point.jsonl");
                append_point_complete_jsonl(&progress, &original.points[0], Duration::ZERO)
                    .unwrap();
                let event: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(progress).unwrap()).unwrap();
                let value = event.get("avg_queries_per_bit").unwrap();
                match queries {
                    Some(q) => assert_eq!(value.as_f64(), Some(q as f64 / 4.0)),
                    None => assert!(value.is_null()),
                }
            }
        }

        #[test]
        fn partial_resume_preserves_query_availability() {
            let db = EbN0Db(3.0);
            let dir = tempfile::tempdir().unwrap();
            let config = SimulationConfig {
                eb_n0_points_db: vec![db],
                checkpoint_dir: Some(dir.path().to_owned()),
                ..resumable_test()
            };
            let hash = compute_config_hash(&config, QUICK_TEST_SEED);
            let ctx = SnrPointContext {
                eb_n0_db: db,
                rate: 0.5,
                config: &config,
                stream: PointStream::new(QUICK_TEST_SEED, db),
                progress_path: None,
                snr_index: 0,
                config_hash: &hash,
                heartbeat_every_frames: Some(1),
                partial: None,
            };
            for (first, next, expected) in [
                (None, None, None),
                (Some(0), Some(0), Some(0.0)),
                (Some(4), Some(8), Some(3.0)),
                (None, Some(8), None),
                (Some(4), None, None),
            ] {
                let mut acc = SnrAccumulator::new(db, 2);
                acc.record_frame(1, 5, first);
                acc.write_partial_checkpoint(dir.path(), &ctx).unwrap();
                let (_, saved) = config.checkpoints(QUICK_TEST_SEED).unwrap();
                let mut resumed = SnrAccumulator::new(db, 2);
                resumed.restore(&saved[&0]);
                resumed.record_frame(0, 7, next);
                let result = resumed.into_result();
                assert_eq!(result.avg_queries_per_bit, expected);
                assert_eq!(result.avg_iterations, Some(6.0));
            }
        }

        /// A partial checkpoint at any frame continues to the counts of an
        /// uninterrupted point, and -0 dB resumes a point stored as 0 dB.
        #[test]
        fn partial_checkpoints_continue_the_frame_streams() {
            let run = |cfg: &SimulationConfig| {
                SimulationRunner::run_coded(&MockEncoder, &MockSoftDecoder, &BpskAwgnChannel, cfg)
                    .unwrap()
                    .to_json()
            };
            let mut cfg = resumable_test();
            cfg.eb_n0_points_db = vec![EbN0Db(0.0)];
            (cfg.min_errors, cfg.max_frames) = (usize::MAX, 9);
            let expected = run(&cfg);
            let hash = compute_config_hash(&cfg, QUICK_TEST_SEED);
            for frames in 1..9 {
                let mut prefix = cfg.clone();
                prefix.max_frames = frames;
                let totals = SimulationRunner::run_coded(
                    &MockEncoder,
                    &MockSoftDecoder,
                    &BpskAwgnChannel,
                    &prefix,
                )
                .unwrap();
                let dir = tempfile::tempdir().unwrap();
                cfg.checkpoint_dir = Some(dir.path().to_owned());
                save_completed_point(&cfg, &hash, 0, &totals.points[0]).unwrap();
                let path = checkpoint_path(dir.path(), 0);
                let partial = std::fs::read_to_string(&path)
                    .unwrap()
                    .replace("\"completed\": true", "\"completed\": false");
                std::fs::write(&path, partial).unwrap();
                assert_eq!(run(&cfg), expected, "continued after {frames} frames");
                cfg.eb_n0_points_db = vec![EbN0Db(-0.0)];
                let resumed = run(&cfg);
                assert_eq!(resumed.replace(":-0,", ":0,"), expected);
                cfg.eb_n0_points_db = vec![EbN0Db(0.0)];
            }
        }

        #[test]
        fn test_uncoded_tracing_events() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("uncoded_trace.jsonl");

            let channel = BpskAwgnChannel;
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(8.0)];
            config.min_errors = 3;
            config.max_frames = 30;
            config.rng_seed = Some(18);
            config.tracing_log_path = Some(tlog.clone());

            let traced = SimulationRunner::run_uncoded_ber_with_channel(&channel, &config).unwrap();
            let mut plain = config.clone();
            plain.tracing_log_path = None;
            let expected =
                SimulationRunner::run_uncoded_ber_with_channel(&channel, &plain).unwrap();
            assert_eq!(
                SimulationRunner::results_to_csv(&traced, true),
                SimulationRunner::results_to_csv(&expected, true)
            );

            let content = std::fs::read_to_string(&tlog).unwrap();

            let objects: Vec<serde_json::Value> = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .enumerate()
                .map(|(i, line)| {
                    serde_json::from_str::<serde_json::Value>(line).unwrap_or_else(|e| {
                        panic!("uncoded trace line {i} is not valid JSON: {e}\nline: {line}")
                    })
                })
                .collect();

            let campaign_starts: Vec<_> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "campaign_start")
                .collect();
            let snr_completeds: Vec<_> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "snr_completed")
                .collect();

            assert_eq!(
                campaign_starts.len(),
                1,
                "uncoded path must emit exactly 1 campaign_start"
            );
            assert_eq!(
                snr_completeds.len(),
                2,
                "uncoded path must emit exactly 2 snr_completed events"
            );

            let cs = campaign_starts[0]["fields"].as_object().unwrap();
            assert!(
                cs.contains_key("config_hash"),
                "campaign_start missing config_hash"
            );
            assert!(
                cs.contains_key("run_uuid"),
                "campaign_start missing run_uuid"
            );
            assert_eq!(cs["seed"], 18);

            for (i, sc) in snr_completeds.iter().enumerate() {
                let f = sc["fields"]
                    .as_object()
                    .unwrap_or_else(|| panic!("snr_completed[{i}] has no 'fields' object"));
                for key in &["eb_n0_db", "ber", "fer", "elapsed_seconds"] {
                    assert!(
                        f.contains_key(*key),
                        "snr_completed[{i}] missing fields.{key}"
                    );
                }
            }
        }

        #[test]
        fn test_uncoded_checkpoint_skip() {
            let tmpdir = tempfile::tempdir().unwrap();
            let ckpt_dir = tmpdir.path().join("uncoded_ckpts");

            let channel = BpskAwgnChannel;
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(8.0)];
            config.min_errors = 3;
            config.max_frames = 30;
            config.rng_seed = Some(88);
            config.checkpoint_dir = Some(ckpt_dir.clone());

            let results1 =
                SimulationRunner::run_uncoded_ber_with_channel(&channel, &config).unwrap();
            assert_eq!(results1.len(), 2);

            for i in 0..2_usize {
                let ckpt_file = ckpt_dir.join(format!("snr_{:04}.json", i));
                assert!(ckpt_file.exists(), "Uncoded checkpoint {i} must exist");
                let content = std::fs::read_to_string(&ckpt_file).unwrap();
                assert!(
                    content.contains("\"completed\": true"),
                    "Uncoded checkpoint {i} must be marked completed"
                );
            }

            // A resumed point does not call its channel.
            struct UnusedChannel;
            impl ChannelModel for UnusedChannel {
                fn transmit_and_demodulate<R: Rng>(
                    &self,
                    _: &BitVec,
                    eb_n0_db: EbN0Db,
                    _: f64,
                    _: &mut R,
                ) -> Vec<Llr> {
                    panic!("computed the stored point at {eb_n0_db} dB")
                }
            }
            let results2 =
                SimulationRunner::run_uncoded_ber_with_channel(&UnusedChannel, &config).unwrap();
            assert_eq!(results2.len(), 2);

            for i in 0..2 {
                assert_eq!(
                    results1[i].num_bits, results2[i].num_bits,
                    "Uncoded checkpoint resume: num_bits must match at SNR point {i}"
                );
                assert_eq!(
                    results1[i].num_bit_errors, results2[i].num_bit_errors,
                    "Uncoded checkpoint resume: num_bit_errors must match at SNR point {i}"
                );
            }
        }

        #[test]
        fn test_parallel_tracing_events() {
            let _serial = TRACING_SUBSCRIBER_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tmpdir = tempfile::tempdir().unwrap();
            let tlog = tmpdir.path().join("parallel_trace.jsonl");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(8.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(42);
            config.tracing_log_path = Some(tlog.clone());

            let _ = SimulationRunner::run_coded_iterative_parallel(
                &encoder,
                || MockIterativeDecoder { last_iterations: 0 },
                &channel,
                &config,
            )
            .unwrap();

            let content = std::fs::read_to_string(&tlog).unwrap();

            let objects: Vec<serde_json::Value> = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .enumerate()
                .map(|(i, line)| {
                    serde_json::from_str::<serde_json::Value>(line).unwrap_or_else(|e| {
                        panic!("parallel trace line {i} is not valid JSON: {e}\nline: {line}")
                    })
                })
                .collect();

            let campaign_starts: Vec<_> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "campaign_start")
                .collect();
            let snr_completeds: Vec<_> = objects
                .iter()
                .filter(|o| o["fields"]["event_type"] == "snr_completed")
                .collect();

            assert_eq!(
                campaign_starts.len(),
                1,
                "parallel path must emit exactly 1 campaign_start"
            );
            assert_eq!(
                snr_completeds.len(),
                2,
                "parallel path must emit exactly 2 snr_completed events"
            );

            let cs = campaign_starts[0]["fields"].as_object().unwrap();
            assert!(
                cs.contains_key("config_hash"),
                "campaign_start missing config_hash"
            );
            assert!(
                cs.contains_key("run_uuid"),
                "campaign_start missing run_uuid"
            );
            assert!(cs.contains_key("seed"), "campaign_start missing seed");

            for (i, sc) in snr_completeds.iter().enumerate() {
                let f = sc["fields"]
                    .as_object()
                    .unwrap_or_else(|| panic!("snr_completed[{i}] has no 'fields' object"));
                for key in &["eb_n0_db", "fer", "ber", "elapsed_seconds"] {
                    assert!(
                        f.contains_key(*key),
                        "snr_completed[{i}] missing fields.{key}"
                    );
                }
            }
        }

        #[test]
        fn test_parallel_checkpoint_skip() {
            let tmpdir = tempfile::tempdir().unwrap();
            let ckpt_dir = tmpdir.path().join("parallel_ckpts");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(8.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(42);
            config.checkpoint_dir = Some(ckpt_dir.clone());

            let results1 = SimulationRunner::run_coded_iterative_parallel(
                &encoder,
                || MockIterativeDecoder { last_iterations: 0 },
                &channel,
                &config,
            )
            .unwrap();
            assert_eq!(results1.points.len(), 2);

            for i in 0..2_usize {
                let ckpt_file = ckpt_dir.join(format!("snr_{:04}.json", i));
                assert!(ckpt_file.exists(), "Parallel checkpoint {i} must exist");
                let content = std::fs::read_to_string(&ckpt_file).unwrap();
                assert!(
                    content.contains("\"completed\": true"),
                    "Parallel checkpoint {i} must be marked completed"
                );
            }

            let results2 = SimulationRunner::run_coded_iterative_parallel(
                &encoder,
                || MockIterativeDecoder { last_iterations: 0 },
                &channel,
                &config,
            )
            .unwrap();
            assert_eq!(results2.points.len(), 2);

            assert_eq!(results1.to_json(), results2.to_json());
        }

        #[cfg(feature = "parallel")]
        #[test]
        fn test_parallel_checkpoints_restore_results_and_recompute_a_missing_point() {
            for max_frames in [0, 20] {
                for extension in ["csv", "json"] {
                    let tmpdir = tempfile::tempdir().unwrap();
                    let path = tmpdir.path().join(format!("results.{extension}"));
                    let mut config = resumable_test();
                    config.eb_n0_points_db = vec![EbN0Db(0.0), EbN0Db(1.0)];
                    config.min_errors = 3;
                    config.max_frames = max_frames;
                    config.rng_seed = Some(42);
                    config.output_path = Some(path.clone());
                    config.checkpoint_dir = Some(tmpdir.path().join("ckpts"));
                    let run = |workers| {
                        rayon::ThreadPoolBuilder::new()
                            .num_threads(workers)
                            .build()
                            .unwrap()
                            .install(|| {
                                SimulationRunner::run_coded_iterative_parallel(
                                    &MockEncoder,
                                    || MockIterativeDecoder { last_iterations: 0 },
                                    &BpskAwgnChannel,
                                    &config,
                                )
                                .unwrap()
                            })
                    };
                    let first = run(1);
                    let original_output = std::fs::read(&path).unwrap();
                    assert!(first.points.iter().all(|p| p.avg_queries_per_bit.is_none()));
                    for workers in [2, 4] {
                        assert_eq!(first.to_json(), run(workers).to_json());
                        assert_eq!(original_output, std::fs::read(&path).unwrap());
                    }
                    // Resume one point and recompute the other under a new worker count.
                    std::fs::remove_file(checkpoint_path(
                        config.checkpoint_dir.as_ref().unwrap(),
                        1,
                    ))
                    .unwrap();
                    std::fs::remove_file(&path).unwrap();
                    assert_eq!(first.to_json(), run(4).to_json());
                    assert_eq!(original_output, std::fs::read(&path).unwrap());
                }
            }
        }

        #[test]
        fn csv_resume_skips_completed_points_without_appending() {
            let dir = tempfile::tempdir().unwrap();
            let csv = dir.path().join("results.csv");
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(1.0), EbN0Db(2.0)];
            config.min_errors = 1;
            config.max_frames = 2;
            config.output_path = Some(csv.clone());
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let run = |make_decoder| {
                SimulationRunner::run_coded_iterative_parallel(
                    &MockEncoder,
                    make_decoder,
                    &channel,
                    &config,
                )
                .unwrap()
            };
            let first =
                run((|| MockIterativeDecoder { last_iterations: 0 })
                    as fn() -> MockIterativeDecoder);
            let rows = std::fs::read(&csv).unwrap();
            let progress = progress_path_for(&csv);
            let events = std::fs::read(&progress).unwrap();
            let resumed = run(|| {
                panic!("CSV-resumed points must skip the worker that appends completion records")
            });
            assert_eq!(resumed.to_csv(true), first.to_csv(true));
            assert_eq!(std::fs::read(&csv).unwrap(), rows);
            assert_eq!(std::fs::read(progress).unwrap(), events);

            // Inspect the CSV while the uncached point is running, before the
            // final ordered rewrite could hide an appended duplicate.
            let prefix = first.points[..1].to_vec();
            let partial = SimulationResults { points: prefix }.to_csv(true);
            std::fs::write(&csv, &partial).unwrap();
            let mixed = SimulationRunner::run_coded_iterative_parallel(
                &MockEncoder,
                || {
                    assert_eq!(std::fs::read_to_string(&csv).unwrap(), partial);
                    MockIterativeDecoder { last_iterations: 0 }
                },
                &channel,
                &config,
            )
            .unwrap();
            assert_eq!(mixed.to_csv(true), first.to_csv(true));
        }

        /// A stored row that stopped at the frame limit is complete.
        #[test]
        fn csv_resume_skips_points_that_stopped_at_the_frame_limit() {
            let dir = tempfile::tempdir().unwrap();
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(1.0), EbN0Db(2.0)];
            config.min_errors = 1;
            config.max_frames = 2;
            let channel = |fail| RefusingChannel { fail };
            for parallel in [false, true] {
                config.output_path = Some(dir.path().join(format!("{parallel}.csv")));
                let run = |fail| {
                    let decoder = || MockIterativeDecoder { last_iterations: 0 };
                    if parallel {
                        SimulationRunner::run_coded_iterative_parallel(
                            &MockEncoder,
                            decoder,
                            &channel(fail),
                            &config,
                        )
                        .unwrap()
                    } else {
                        SimulationRunner::run_coded_iterative(
                            &MockEncoder,
                            &mut decoder(),
                            &channel(fail),
                            &config,
                        )
                        .unwrap()
                    }
                };
                let first = run(false);
                assert!(first.points.iter().all(|point| point.num_frame_errors == 0));
                assert_eq!(run(true).to_csv(true), first.to_csv(true));
            }
        }

        /// JSON has no form for a non-finite Eb/N0; the configuration hash
        /// identifies the point.
        #[test]
        fn a_checkpoint_at_a_non_finite_point_resumes() {
            let dir = tempfile::tempdir().unwrap();
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(f64::INFINITY)];
            config.checkpoint_dir = Some(dir.path().join("checkpoints"));
            let first = SimulationRunner::run_points(&config, |_, db, _| {
                SimulationResult::from_coded_counts(db, 40, 3, 10, 2, 50, Some(60))
            })
            .unwrap();
            let resumed =
                SimulationRunner::run_points(&config, |_, _, _| panic!("computed a stored point"))
                    .unwrap();
            assert_eq!(resumed.to_csv(true), first.to_csv(true));
        }

        /// Noiseless; `fail` refuses every frame.
        struct RefusingChannel {
            fail: bool,
        }

        impl ChannelModel for RefusingChannel {
            fn transmit_and_demodulate<R: Rng>(
                &self,
                bits: &BitVec,
                eb_n0_db: EbN0Db,
                rate: f64,
                rng: &mut R,
            ) -> Vec<Llr> {
                assert!(!self.fail, "computed the stored point at {eb_n0_db} dB");
                let flip_positions = Vec::new();
                DeterministicChannel { flip_positions }
                    .transmit_and_demodulate(bits, eb_n0_db, rate, rng)
            }
        }

        #[test]
        fn test_parallel_checkpoint_resume_appends_no_progress_entries() {
            let tmpdir = tempfile::tempdir().unwrap();
            let csv_path = tmpdir.path().join("results.csv");
            let jsonl_path = tmpdir.path().join("results.progress.jsonl");

            let encoder = MockEncoder;
            let channel = DeterministicChannel {
                flip_positions: vec![0, 1],
            };
            let mut config = resumable_test();
            config.eb_n0_points_db = vec![EbN0Db(4.0), EbN0Db(8.0)];
            config.min_errors = 3;
            config.max_frames = 20;
            config.rng_seed = Some(42);
            config.output_path = Some(csv_path);
            config.checkpoint_dir = Some(tmpdir.path().join("ckpts"));

            let run = || {
                SimulationRunner::run_coded_iterative_parallel(
                    &encoder,
                    || MockIterativeDecoder { last_iterations: 0 },
                    &channel,
                    &config,
                )
                .unwrap()
            };
            let first = run();
            let original_csv = std::fs::read(config.output_path.as_ref().unwrap()).unwrap();
            let completions = |path: &Path| {
                std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .filter(|l| l.contains("\"type\":\"point_complete\""))
                    .count()
            };
            assert_eq!(completions(&jsonl_path), 2);

            let resumed = run();
            assert_eq!(
                completions(&jsonl_path),
                2,
                "checkpoint-resumed points must not be logged again"
            );
            assert_eq!(first.to_json(), resumed.to_json());
            assert_eq!(
                original_csv,
                std::fs::read(config.output_path.as_ref().unwrap()).unwrap()
            );
        }
    }
}

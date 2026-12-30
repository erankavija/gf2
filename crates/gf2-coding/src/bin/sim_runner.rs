//! Simulation campaign runner: reads a TOML campaign of LDPC, product-code and
//! GLDPC curves and runs each through [`SimulationRunner`].

use gf2_coding::{EbN0Db, EsN0Db};
use serde::de::Error as _;
use serde::Deserialize;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use gf2_coding::crc::CrcCode;
use gf2_coding::drm::DrmCode;
use gf2_coding::fading::{QpskRicianChannelModel, RicianConfig};
use gf2_coding::gldpc::{GldpcDecoder, GldpcDecoderConfig, QcGldpcCode};
use gf2_coding::grand::OrbGrandConfig;
use gf2_coding::ldpc::nr_5g::{Nr5gRateMatchedDecoder, NrBaseGraph};
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig, QuasiCyclicLdpc};
use gf2_coding::product::{
    ChasePyndiahConfig, ChasePyndiahDecoder, ComponentEngine, ExtendedBchComponent, ProductCode,
    TurboDecoder, TurboDecoderConfig,
};
use gf2_coding::simulation::campaign::{
    ChannelKind, ComponentCode, CurveType, GldpcVariant, LdpcAlgorithm,
};
use gf2_coding::simulation::{
    BpskAwgnChannel, ChannelModel, IdentityPart, LinkIdentity, SimulationConfig, SimulationResult,
    SimulationResults, SimulationRunner,
};
use gf2_coding::traits::block::BlockCode;

/// TOML channel parameters for one curve.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelToml {
    kind: ChannelKind,
    /// Rician LOS-to-scatter power ratio.
    k_factor: Option<f64>,
    /// Number of QPSK symbols per coherence block.
    coherence_block: Option<usize>,
    /// Number of coherence blocks per frame.
    taps: Option<usize>,
}

/// Either channel behind one type, so the helpers stay generic over `ChannelModel`.
enum AnyChannel {
    Awgn(BpskAwgnChannel),
    Rician(QpskRicianChannelModel, RicianConfig),
}

/// The identity part that `text` spells.
fn identity_part(text: String) -> IdentityPart {
    text.parse()
        .expect("the runner's descriptions are valid identity parts")
}

impl AnyChannel {
    /// The modulation, channel, their parameters and the demapping.
    fn identity(&self) -> IdentityPart {
        match self {
            AnyChannel::Awgn(channel) => channel.into(),
            AnyChannel::Rician(_, config) => {
                let RicianConfig {
                    k_factor,
                    coherence_block,
                    taps,
                } = config;
                identity_part(format!(
                    "qpsk rician k_factor={k_factor} coherence_block={coherence_block} \
                     taps={taps} demap={}",
                    self.demap_method().name()
                ))
            }
        }
    }

    /// Checks that a codeword of `n` bits fits one frame of the channel.
    fn check_codeword(&self, n: usize) -> Result<(), String> {
        let AnyChannel::Rician(_, config) = self else {
            return Ok(());
        };
        if !n.is_multiple_of(2) {
            return Err(format!(
                "rician channel requires an even codeword length, got {n}"
            ));
        }
        let capacity = config.frame_bits();
        if n > capacity {
            return Err(format!(
                "codeword of {n} bits exceeds the rician frame of \
                 2 * `taps` * `coherence_block` = {capacity} bits"
            ));
        }
        Ok(())
    }
}

impl ChannelModel for AnyChannel {
    fn batch_alignment(&self) -> usize {
        match self {
            AnyChannel::Awgn(c) => c.batch_alignment(),
            AnyChannel::Rician(c, _) => c.batch_alignment(),
        }
    }

    fn demap_method(&self) -> gf2_coding::modem::DemapMethod {
        match self {
            AnyChannel::Awgn(c) => c.demap_method(),
            AnyChannel::Rician(c, _) => c.demap_method(),
        }
    }

    fn es_n0_db(&self, eb_n0_db: EbN0Db, rate: f64) -> Option<EsN0Db> {
        match self {
            AnyChannel::Awgn(c) => c.es_n0_db(eb_n0_db, rate),
            AnyChannel::Rician(c, _) => c.es_n0_db(eb_n0_db, rate),
        }
    }

    fn transmit_and_demodulate<R: rand::Rng>(
        &self,
        bits: &gf2_core::BitVec,
        eb_n0_db: EbN0Db,
        rate: f64,
        rng: &mut R,
    ) -> Vec<gf2_coding::llr::Llr> {
        match self {
            AnyChannel::Awgn(c) => c.transmit_and_demodulate(bits, eb_n0_db, rate, rng),
            AnyChannel::Rician(c, _) => c.transmit_and_demodulate(bits, eb_n0_db, rate, rng),
        }
    }
}

/// An absent `channel` key selects BPSK/AWGN.
fn build_channel(cfg: Option<&ChannelToml>) -> Result<AnyChannel, String> {
    match cfg {
        None => Ok(AnyChannel::Awgn(BpskAwgnChannel)),
        Some(ch) => match ch.kind {
            ChannelKind::Awgn => Ok(AnyChannel::Awgn(BpskAwgnChannel)),
            ChannelKind::Rician => {
                let rician_cfg = RicianConfig {
                    k_factor: ch.k_factor.ok_or("rician channel requires `k_factor`")?,
                    coherence_block: ch
                        .coherence_block
                        .ok_or("rician channel requires `coherence_block`")?,
                    taps: ch.taps.ok_or("rician channel requires `taps`")?,
                };
                let RicianConfig {
                    k_factor,
                    coherence_block,
                    taps,
                } = rician_cfg;
                if !(k_factor.is_finite() && k_factor >= 0.0) {
                    return Err(format!(
                        "`k_factor` must be finite and >= 0, got {k_factor}"
                    ));
                }
                if coherence_block == 0 || taps == 0 {
                    return Err(format!(
                        "`coherence_block` and `taps` must be positive, \
                         got {coherence_block} and {taps}"
                    ));
                }
                if taps
                    .checked_mul(coherence_block)
                    .and_then(|symbols| symbols.checked_mul(2))
                    .is_none()
                {
                    return Err(format!(
                        "`taps` {taps} times `coherence_block` {coherence_block} is too large"
                    ));
                }
                Ok(AnyChannel::Rician(
                    QpskRicianChannelModel::new(rician_cfg),
                    rician_cfg,
                ))
            }
        },
    }
}

/// Top-level campaign configuration, deserialized from a TOML file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CampaignConfig {
    campaign: CampaignMeta,
    curve: Vec<CurveConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CampaignMeta {
    /// Human-readable campaign name (used in log output).
    name: String,
    /// Directory where result CSV/JSON files are written.
    output_dir: String,
}

fn base_graph_number<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NrBaseGraph>, D::Error> {
    let number = u8::deserialize(deserializer)?;
    NrBaseGraph::from_number(number)
        .map(Some)
        .ok_or_else(|| D::Error::custom(format!("`base_graph` must be 1 or 2, got {number}")))
}

/// Configuration for a single simulation curve.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CurveConfig {
    /// Unique name used in output file names and `--curve` filtering.
    name: String,
    #[serde(rename = "type")]
    curve_type: CurveType,

    /// 5G NR base graph, written as 1 or 2.
    #[serde(default, deserialize_with = "base_graph_number")]
    base_graph: Option<NrBaseGraph>,
    /// Target codeword length after rate matching.
    n: Option<usize>,
    /// Target message length after rate matching.
    k: Option<usize>,
    algorithm: Option<LdpcAlgorithm>,
    /// Scaling factor for NMS / offset for offset-MS.
    scale: Option<f32>,

    component: Option<ComponentCode>,
    turbo: Option<TurboConfig>,

    variant: Option<GldpcVariant>,
    /// SOGRAND configuration for GLDPC check-node decoder.
    sogrand: Option<SograndConfig>,

    /// Optional channel selection; omit for BPSK/AWGN (default).
    channel: Option<ChannelToml>,
    /// Eb/N0 sweep range.
    snr: SnrRange,
    /// Root beneath which this curve stores its own point checkpoints.
    checkpoint_dir: Option<PathBuf>,
    /// Minimum number of frame errors to collect per SNR point.
    min_errors: usize,
    /// Maximum number of frames to transmit per SNR point.
    max_frames: usize,
}

/// Eb/N0 sweep specification: the points `start + i * step` up to and
/// including `stop`, in decimal arithmetic on the numbers as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnrRange {
    start: f64,
    stop: f64,
    step: f64,
}

impl SnrRange {
    /// Expands the range. Each point is the `f64` nearest to its exact decimal
    /// value, the same one that value has when written on its own.
    ///
    /// # Errors
    ///
    /// Returns a message if `step` is not positive, a number is not finite, or
    /// the three at their common number of decimals exceed the `i128` range.
    fn to_points(&self) -> Result<Vec<EbN0Db>, String> {
        let numbers = [self.start, self.stop, self.step];
        if self.step.is_nan() || self.step <= 0.0 {
            return Err(format!("SNR step must be positive, got {}", self.step));
        }
        if !numbers.iter().all(|v| v.is_finite()) {
            return Err(format!("SNR range must be finite, got {numbers:?}"));
        }
        // `Display` prints the shortest decimal that parses back to the value.
        let texts = numbers.map(|v| v.to_string());
        let decimals = |text: &String| text.split_once('.').map_or(0, |(_, frac)| frac.len());
        let scale = texts.iter().map(decimals).max().unwrap_or(0);
        let scaled = |text: &String| {
            let zeros = "0".repeat(scale - decimals(text));
            let digits = text.replace('.', "") + &zeros;
            digits
                .parse::<i128>()
                .map_err(|e| format!("SNR range value {text} at {scale} decimals: {e}"))
        };
        let (start, stop, step) = (scaled(&texts[0])?, scaled(&texts[1])?, scaled(&texts[2])?);
        Ok(std::iter::successors(Some(start), |v| v.checked_add(step))
            .take_while(|v| *v <= stop)
            .map(|v| EbN0Db(format!("{v}e-{scale}").parse().expect("a decimal number")))
            .collect())
    }
}

/// Turbo decoder parameters embedded in a product-code curve.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TurboConfig {
    /// Frames per worker in a parallel product batch. By default, divide the
    /// outstanding frame-error target among workers, rounding up with at least
    /// one frame each: a frame can contribute at most one frame error. Batches
    /// are capped by the remaining frame limit. Ordered folding keeps results
    /// identical for every batch size and worker count.
    frames_per_worker_chunk: Option<NonZeroUsize>,
    max_iterations: usize,
    alpha: f32,
    /// Final alpha for iteration-dependent schedule (Chase-Pyndiah style).
    alpha_final: Option<f32>,
    /// Maximum absolute extrinsic LLR value.
    extrinsic_clamp: Option<f32>,
    list_size: usize,
    max_queries: usize,
    /// Per-component list-BLER early-stop threshold of `@/citation/Yuan2025` § V:
    /// a SOGRAND component decode stops once the list holds `list_size`
    /// codewords or the predicted list-BLER falls below this value. The turbo
    /// loop still stops only when every row and column is a valid component
    /// codeword.
    list_bler_threshold: Option<f64>,
    /// Disable early termination (always run max_iterations).
    no_early_termination: Option<bool>,
    /// Use Pyndiah-style extrinsic: L_E = L_APP - L_Ch (not subtracting L_A).
    pyndiah_extrinsic: Option<bool>,
    /// Component SISO decoder.
    #[serde(default)]
    engine: ComponentEngine,
    /// Use the Chase-Pyndiah decoder in place of `engine`.
    chase_pyndiah: Option<ChasePyndiahToml>,
}

impl TurboConfig {
    fn chase_config(&self) -> Option<ChasePyndiahConfig> {
        let options = self.chase_pyndiah.as_ref()?;
        let mut config = ChasePyndiahConfig {
            max_iterations: options.max_iterations.unwrap_or(self.max_iterations),
            ..ChasePyndiahConfig::default()
        };
        if let Some(p) = options.p {
            config.p = p;
        }
        Some(config)
    }

    #[cfg(not(feature = "hip"))]
    fn requests_gpu(&self) -> bool {
        self.chase_pyndiah.is_none() && self.engine == ComponentEngine::GpuBcjr
    }
}

/// Chase-Pyndiah decoder parameters (optional override in TOML).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChasePyndiahToml {
    /// Chase search depth (number of least reliable positions).
    p: Option<usize>,
    /// Maximum turbo iteration pairs (overrides `TurboConfig::max_iterations`).
    max_iterations: Option<usize>,
}

/// SOGRAND check-node decoder parameters for GLDPC curves.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SograndConfig {
    list_size: usize,
    max_queries: usize,
    /// Set for codes whose codewords all have even weight, such as extended BCH.
    #[serde(default)]
    even_code: bool,
    /// Extrinsic damping factor for check-to-variable messages.
    #[serde(default = "default_alpha")]
    alpha: f32,
    /// Maximum absolute LLR value for variable-node beliefs.
    #[serde(default = "default_saturation")]
    llr_saturation: f32,
}

fn default_alpha() -> f32 {
    0.7
}

fn default_saturation() -> f32 {
    25.0
}

struct CliArgs {
    /// Path to the TOML campaign file (first positional argument).
    toml_path: String,
    /// Curve name filter (may be specified more than once).
    curves: Vec<String>,
    /// Compute the points, or the frames of a product code, over rayon
    /// workers with the `parallel` feature. The counts are those without it.
    parallel: bool,
    /// Override RNG seed.
    seed: u64,
    /// Print what would run without executing.
    dry_run: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err(
            "Usage: sim_runner <campaign.toml> [--curve <name>]... [--parallel] [--seed <n>] [--dry-run]"
                .to_string(),
        );
    }

    let mut toml_path: Option<String> = None;
    let mut curves = Vec::new();
    let mut parallel = false;
    let mut seed: u64 = 42;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--curve" => {
                i += 1;
                if i >= args.len() {
                    return Err("--curve requires a value".to_string());
                }
                curves.push(args[i].clone());
            }
            "--parallel" => parallel = true,
            "--dry-run" => dry_run = true,
            "--seed" => {
                i += 1;
                if i >= args.len() {
                    return Err("--seed requires a value".to_string());
                }
                seed = args[i].parse().map_err(|e| format!("invalid seed: {e}"))?;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option: {other}"));
            }
            positional => {
                if toml_path.is_some() {
                    return Err(format!("unexpected positional argument: {positional}"));
                }
                toml_path = Some(positional.to_string());
            }
        }
        i += 1;
    }

    let toml_path =
        toml_path.ok_or_else(|| "missing required <campaign.toml> argument".to_string())?;

    Ok(CliArgs {
        toml_path,
        curves,
        parallel,
        seed,
        dry_run,
    })
}

fn load_campaign(path: &str) -> Result<CampaignConfig, String> {
    let content =
        std::fs::read_to_string(path).map_err(|e| format!("failed to read {path}: {e}"))?;
    let campaign: CampaignConfig =
        toml::from_str(&content).map_err(|e| format!("failed to parse {path}: {e}"))?;
    #[cfg(not(feature = "parallel"))]
    if campaign
        .curve
        .iter()
        .filter_map(|curve| curve.turbo.as_ref())
        .any(|turbo| turbo.frames_per_worker_chunk.is_some())
    {
        return Err("frames_per_worker_chunk requires the parallel feature".into());
    }
    let mut stems = std::collections::HashSet::new();
    for curve in &campaign.curve {
        let stem = curve.output_settings().0;
        if !stems.insert(PathBuf::from(&stem)) {
            return Err(format!("{path}: duplicate curve output {stem}"));
        }
    }
    Ok(campaign)
}

fn resolve_algorithm(
    algorithm: LdpcAlgorithm,
    scale: Option<f32>,
) -> Result<DecoderAlgorithm, String> {
    match algorithm {
        LdpcAlgorithm::NormalizedMinSum => {
            let alpha = scale.unwrap_or(0.75);
            if !(alpha > 0.0 && alpha <= 1.0) {
                return Err(format!("nms requires a `scale` in (0, 1], got {alpha}"));
            }
            Ok(DecoderAlgorithm::NormalizedMinSum(alpha))
        }
        LdpcAlgorithm::MinSum => Ok(DecoderAlgorithm::MinSum),
        LdpcAlgorithm::SumProduct => Ok(DecoderAlgorithm::SumProduct),
        LdpcAlgorithm::OffsetMinSum => {
            let beta = scale.ok_or("offset_ms requires a `scale` (beta) value")?;
            if !(beta.is_finite() && beta >= 0.0) {
                return Err(format!(
                    "offset_ms requires a finite `scale` >= 0, got {beta}"
                ));
            }
            Ok(DecoderAlgorithm::OffsetMinSum(beta))
        }
    }
}

/// Checks the SOGRAND list size.
fn check_list_size(list_size: usize) -> Result<(), String> {
    if list_size == 0 {
        return Err("`list_size` must be positive".into());
    }
    Ok(())
}

/// Checks the factor `name`, which scales LLRs.
fn check_factor(name: &str, value: f32) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("`{name}` must be finite, got {value}"));
    }
    Ok(())
}

/// Checks the bound `name`, to which LLR magnitudes are clamped.
fn check_bound(name: &str, value: f32) -> Result<(), String> {
    if value.is_nan() || value < 0.0 {
        return Err(format!("`{name}` must be >= 0, got {value}"));
    }
    Ok(())
}

impl CurveConfig {
    // The CSV path selects rows for resume before either execution mode starts.
    fn output_settings(&self) -> (String, usize) {
        let cp = match (self.curve_type, &self.turbo) {
            (CurveType::Product, Some(turbo)) => turbo.chase_config(),
            _ => None,
        };
        match cp {
            Some(cp) => (
                format!("{}.chase-p{}-i{}", self.name, cp.p, cp.max_iterations),
                cp.max_iterations,
            ),
            None => (self.name.clone(), 50),
        }
    }
}

/// The sweep of `curve` without its link, which [`run_curve`] adds once it has
/// resolved the code and the decoder.
fn build_sim_config(
    curve: &CurveConfig,
    output_dir: &str,
    seed: u64,
) -> Result<SimulationConfig, String> {
    let snr_points = curve.snr.to_points()?;
    let (stem, max_decoder_iterations) = curve.output_settings();
    let output_csv = format!("{output_dir}/{stem}.csv");
    Ok(SimulationConfig {
        eb_n0_points_db: snr_points,
        min_errors: curve.min_errors,
        max_frames: curve.max_frames,
        max_decoder_iterations,
        link: None,
        rng_seed: Some(seed),
        output_path: Some(PathBuf::from(output_csv)),
        checkpoint_dir: curve.checkpoint_dir.as_ref().map(|root| root.join(&stem)),
        tracing_log_path: None,
        heartbeat_every_frames: None,
        interrupt: Default::default(),
    })
}

fn run_curve(
    curve: &CurveConfig,
    output_dir: &str,
    parallel: bool,
    seed: u64,
    interrupt: &Arc<AtomicBool>,
) -> Result<SimulationResults, String> {
    #[cfg(not(feature = "sim-observability"))]
    if curve.checkpoint_dir.is_some() {
        return Err("checkpoint_dir requires sim-observability".into());
    }
    let mut config = SimulationConfig {
        interrupt: Arc::clone(interrupt),
        ..build_sim_config(curve, output_dir, seed)?
    };
    let channel = build_channel(curve.channel.as_ref())?;
    let link = |code: String, decoder: IdentityPart| {
        Some(LinkIdentity::new(
            identity_part(code),
            channel.identity(),
            decoder,
        ))
    };

    let results = match curve.curve_type {
        CurveType::Ldpc => {
            let bg = curve.base_graph.ok_or("ldpc curve requires `base_graph`")?;
            let n = curve.n.ok_or("ldpc curve requires `n`")?;
            let k = curve.k.ok_or("ldpc curve requires `k`")?;
            let algorithm = curve.algorithm.ok_or("ldpc curve requires `algorithm`")?;
            let algorithm = resolve_algorithm(algorithm, curve.scale)?;

            if n <= k {
                return Err(format!(
                    "`n` must be greater than `k`, got n = {n}, k = {k}"
                ));
            }
            channel.check_codeword(n)?;
            let rm_code =
                QuasiCyclicLdpc::nr_5g_rate_matched(bg, n, k).map_err(|e| e.to_string())?;
            let decoder_config = DecoderConfig::new(algorithm, true);
            let mut decoder = Nr5gRateMatchedDecoder::with_config(rm_code.clone(), decoder_config);
            config.link = link(
                format!("nr_5g bg={} n={n} k={k}", bg.number()),
                decoder.config().into(),
            );

            if parallel {
                let rm_f = rm_code.clone();
                SimulationRunner::run_coded_iterative_parallel(
                    &rm_code,
                    move || Nr5gRateMatchedDecoder::with_config(rm_f.clone(), decoder_config),
                    &channel,
                    &config,
                )
            } else {
                SimulationRunner::run_coded_iterative(&rm_code, &mut decoder, &channel, &config)
            }
            .map_err(|e| e.to_string())?
        }
        CurveType::Product => {
            let component = curve
                .component
                .ok_or("product curve requires `component`")?;
            let turbo_cfg = curve
                .turbo
                .as_ref()
                .ok_or("product curve requires `turbo` config")?;
            let product = ProductCurve {
                name: &curve.name,
                turbo: turbo_cfg,
                link: &|decoder| link(format!("product component={}", component.name()), decoder),
                channel: &channel,
                config,
                parallel,
            };
            match component {
                ComponentCode::Ebch16x11 => {
                    run_product(ExtendedBchComponent::ebch_16_11(), product)
                }
                ComponentCode::Ebch16x7 => run_product(ExtendedBchComponent::ebch_16_7(), product),
                ComponentCode::Ebch32x26 => {
                    run_product(ExtendedBchComponent::ebch_32_26(), product)
                }
                ComponentCode::Ebch64x57 => {
                    run_product(ExtendedBchComponent::ebch_64_57(), product)
                }
                ComponentCode::Crc25x15 => run_product(CrcCode::crc_25_15(), product),
                ComponentCode::Drm32x21 => run_product(DrmCode::drm_32_21(), product),
                ComponentCode::Drm32x21Dynamic => {
                    run_product(DrmCode::drm_32_21_dynamic(), product)
                }
            }?
        }
        CurveType::Gldpc => {
            let variant = curve.variant.ok_or("gldpc curve requires `variant`")?;
            let code = match variant {
                GldpcVariant::Lentmaier1024 => QcGldpcCode::lentmaier_1024(),
            };
            channel.check_codeword(BlockCode::n(&code))?;
            if let Some(sc) = &curve.sogrand {
                check_list_size(sc.list_size)?;
                check_factor("alpha", sc.alpha)?;
                check_bound("llr_saturation", sc.llr_saturation)?;
            }

            let decoder_config = curve.sogrand.as_ref().map_or_else(
                || GldpcDecoderConfig::for_code(&code),
                |sc| GldpcDecoderConfig {
                    component: OrbGrandConfig {
                        list_size: sc.list_size,
                        max_queries: sc.max_queries,
                        even_code: sc.even_code,
                        ..OrbGrandConfig::default()
                    },
                    alpha: sc.alpha,
                    llr_saturation: sc.llr_saturation,
                },
            );
            config.link = link(
                format!("gldpc variant={}", variant.name()),
                (&decoder_config).into(),
            );
            let decoder_code = code.clone();
            let make_decoder =
                move || GldpcDecoder::with_config(decoder_code.clone(), decoder_config.clone());

            if parallel {
                SimulationRunner::run_coded_iterative_parallel(
                    &code,
                    make_decoder,
                    &channel,
                    &config,
                )
            } else {
                let mut decoder = make_decoder();
                SimulationRunner::run_coded_iterative(&code, &mut decoder, &channel, &config)
            }
            .map_err(|e| e.to_string())?
        }
    };

    Ok(results)
}

fn build_turbo_decoder_config(turbo_cfg: &TurboConfig) -> TurboDecoderConfig {
    TurboDecoderConfig {
        max_iterations: turbo_cfg.max_iterations,
        alpha: turbo_cfg.alpha,
        alpha_final: turbo_cfg.alpha_final,
        extrinsic_clamp: turbo_cfg.extrinsic_clamp,
        list_size: turbo_cfg.list_size,
        max_queries: turbo_cfg.max_queries,
        list_bler_threshold: turbo_cfg.list_bler_threshold,
        no_early_termination: turbo_cfg.no_early_termination.unwrap_or(false),
        pyndiah_extrinsic: turbo_cfg.pyndiah_extrinsic.unwrap_or(false),
        engine: turbo_cfg.engine,
    }
}

/// A product-code curve before its decoder is built.
struct ProductCurve<'a> {
    name: &'a str,
    turbo: &'a TurboConfig,
    /// The link of the curve with a decoder.
    link: &'a dyn Fn(IdentityPart) -> Option<LinkIdentity>,
    channel: &'a AnyChannel,
    config: SimulationConfig,
    parallel: bool,
}

/// Runs `curve` on the engine that its first decoder resolves to, which the
/// results record.
fn run_product<C>(component: C, curve: ProductCurve<'_>) -> Result<SimulationResults, String>
where
    C: gf2_coding::product::ProductComponent + Clone + Send + Sync + 'static,
{
    let ProductCurve {
        name,
        turbo,
        link,
        channel,
        mut config,
        parallel,
    } = curve;
    let product = ProductCode::new(component.clone());
    channel.check_codeword(product.n())?;

    let mut decoder = product_decoder(component.clone(), turbo, turbo.engine)?;
    let engine = decoder.engine;
    if engine != turbo.engine {
        eprintln!(
            "Curve {name} requested {} and is falling back to {}, which its results record.",
            turbo.engine.name(),
            engine.name()
        );
    }
    config.link = link(decoder.identity);

    if parallel {
        // The workers build their own and need its device memory.
        drop(decoder.decode);
        run_product_frame_parallel(
            product,
            || product_decoder(component.clone(), turbo, engine),
            engine,
            turbo.frames_per_worker_chunk,
            channel,
            &config,
        )
    } else {
        SimulationRunner::run_with_decoder(&product, &mut decoder.decode, channel, &config)
            .map_err(|e| e.to_string())
    }
}

/// Boxed decode closure used by per-thread decoder instances.
type ProductDecodeFn = Box<dyn FnMut(&[gf2_coding::llr::Llr]) -> gf2_coding::traits::DecoderResult>;

struct ProductDecoder {
    decode: ProductDecodeFn,
    /// The engine that decodes. Chase-Pyndiah reads none and keeps the
    /// requested one.
    engine: ComponentEngine,
    identity: IdentityPart,
}

/// Builds the decoder `turbo_cfg` selects for the product code of `component`,
/// with `engine` in place of the configured one.
fn product_decoder<C>(
    component: C,
    turbo_cfg: &TurboConfig,
    engine: ComponentEngine,
) -> Result<ProductDecoder, String>
where
    C: gf2_coding::product::ProductComponent + Clone + 'static,
{
    if let Some(cp) = turbo_cfg.chase_config() {
        let identity = (&cp).into();
        let decoder = ChasePyndiahDecoder::with_config(component, cp).map_err(|e| e.to_string())?;
        Ok(ProductDecoder {
            decode: Box::new(move |llrs| decoder.decode(llrs).into()),
            engine,
            identity,
        })
    } else {
        check_factor("alpha", turbo_cfg.alpha)?;
        if let Some(alpha_final) = turbo_cfg.alpha_final {
            check_factor("alpha_final", alpha_final)?;
        }
        if let Some(clamp) = turbo_cfg.extrinsic_clamp {
            check_bound("extrinsic_clamp", clamp)?;
        }
        if engine == ComponentEngine::Sogrand {
            check_list_size(turbo_cfg.list_size)?;
        }
        let config = TurboDecoderConfig {
            engine,
            ..build_turbo_decoder_config(turbo_cfg)
        };
        let decoder = TurboDecoder::with_config(component, config).map_err(|e| e.to_string())?;
        Ok(ProductDecoder {
            engine: decoder.engine(),
            identity: (&decoder).into(),
            decode: Box::new(move |llrs| decoder.decode(llrs).into()),
        })
    }
}

/// Decoder statistics of one simulated frame.
struct FrameOutcome {
    bit_errors: usize,
    iterations: usize,
    queries: Option<usize>,
}

/// Frame-parallel product-code simulation: SNR points run sequentially and the
/// frames of each point are decoded in chunks over rayon workers, one decoder
/// per worker; without the `parallel` feature the calling thread is the one
/// worker. A chunk's outcomes are folded in frame order until `min_errors`
/// frame errors are collected, so a point's counts are those of the
/// sequential sweep for every worker count, chunk size and schedule.
///
/// # Panics
///
/// Panics if `build_decoder` fails or resolves to another engine than `engine`,
/// the one that `config.link` names. The point in progress is not recorded, and
/// the finished points stay on disk for a resume.
fn run_product_frame_parallel<C, CH>(
    product: ProductCode<C>,
    build_decoder: impl Fn() -> Result<ProductDecoder, String> + Sync,
    engine: ComponentEngine,
    frames_per_worker_chunk: Option<NonZeroUsize>,
    channel: &CH,
    config: &SimulationConfig,
) -> Result<SimulationResults, String>
where
    C: gf2_coding::product::ProductComponent + Clone + Send + Sync + 'static,
    CH: ChannelModel + Sync,
{
    use gf2_coding::simulation::count_bit_errors;
    use gf2_coding::traits::block::BlockEncoder;
    use gf2_core::BitVec;

    let k = product.k();
    let rate = product.rate();

    SimulationRunner::run_points(config, |point_idx, eb_n0_db, stream| {
        let point_start = std::time::Instant::now();

        let mut frames = 0usize;
        let mut frame_errors = 0usize;
        let mut bit_errors = 0usize;
        let mut iterations = 0usize;
        let mut queries = Some(0usize);

        #[cfg(feature = "parallel")]
        let workers = rayon::current_num_threads();
        #[cfg(not(feature = "parallel"))]
        let workers = 1usize;
        let make_decoder = || {
            let resume = format!(
                "The finished points are on disk. The same command resumes the sweep at this \
                 point once its decoder resolves to {}.",
                engine.name()
            );
            let decoder = build_decoder().unwrap_or_else(|error| {
                panic!("stopped at Eb/N0 = {eb_n0_db} dB: {error}. {resume}")
            });
            assert!(
                decoder.engine == engine,
                "stopped at Eb/N0 = {eb_n0_db} dB: the sweep requested {} and a worker's decoder \
                 resolved to {}. {resume}",
                engine.name(),
                decoder.engine.name()
            );
            decoder.decode
        };
        let simulate_frame = |decode_fn: &mut ProductDecodeFn, frame_idx: usize| {
            let mut rng = stream.frame_rng(frame_idx);
            let message = BitVec::random(k, &mut rng);
            let codeword = product.encode(&message).unwrap();
            let llrs = channel.transmit_and_demodulate(&codeword, eb_n0_db, rate, &mut rng);
            let result = decode_fn(&llrs);
            FrameOutcome {
                bit_errors: count_bit_errors(&message, &result.decoded_bits),
                iterations: result.iterations,
                queries: result.queries,
            }
        };

        let mut next_frame = 0usize;
        'point: while next_frame < config.max_frames && frame_errors < config.min_errors {
            let frames_per_worker = frames_per_worker_chunk.map_or_else(
                || {
                    config
                        .min_errors
                        .saturating_sub(frame_errors)
                        .div_ceil(workers)
                        .max(1)
                },
                NonZeroUsize::get,
            );
            let chunk_len = workers.saturating_mul(frames_per_worker);
            let chunk_end = config.max_frames.min(next_frame.saturating_add(chunk_len));
            let frames_of_chunk = next_frame..chunk_end;
            #[cfg(feature = "parallel")]
            let outcomes: Vec<FrameOutcome> = {
                use rayon::prelude::*;
                frames_of_chunk
                    .into_par_iter()
                    .map_init(make_decoder, simulate_frame)
                    .collect()
            };
            #[cfg(not(feature = "parallel"))]
            let outcomes: Vec<FrameOutcome> = {
                let mut decode_fn = make_decoder();
                frames_of_chunk
                    .map(|frame_idx| simulate_frame(&mut decode_fn, frame_idx))
                    .collect()
            };
            for outcome in outcomes {
                frames += 1;
                bit_errors += outcome.bit_errors;
                iterations += outcome.iterations;
                queries = queries
                    .zip(outcome.queries)
                    .map(|(total, frame)| total + frame);
                if outcome.bit_errors > 0 {
                    frame_errors += 1;
                    if frame_errors >= config.min_errors {
                        break 'point;
                    }
                }
            }
            next_frame = chunk_end;
        }

        let sim_result = SimulationResult::from_coded_counts(
            eb_n0_db,
            frames * k,
            bit_errors,
            frames,
            frame_errors,
            iterations,
            queries,
        );

        let point_elapsed = point_start.elapsed();

        let remaining = config.eb_n0_points_db.len() - point_idx - 1;
        let secs = point_elapsed.as_secs();
        let elapsed_str = if secs >= 3600 {
            format!(
                "{}h{:02}m{:02}s",
                secs / 3600,
                (secs % 3600) / 60,
                secs % 60
            )
        } else if secs >= 60 {
            format!("{}m{:02}s", secs / 60, secs % 60)
        } else {
            format!("{:.1}s", point_elapsed.as_secs_f64())
        };
        eprintln!(
            "[{} dB] DONE: BER={:.2e} BLER={:.2e} ({} errs / {} frames) in {} [{} pts remain]",
            eb_n0_db, sim_result.ber, sim_result.bler, frame_errors, frames, elapsed_str, remaining,
        );

        sim_result
    })
    .map_err(|e| e.to_string())
}

fn print_dry_run(
    campaign: &CampaignConfig,
    curves: &[&CurveConfig],
    seed: u64,
    parallel: bool,
) -> Result<(), String> {
    println!("Campaign: {}", campaign.campaign.name);
    println!("Output:   {}", campaign.campaign.output_dir);
    println!("Seed:     {seed}");
    println!("Parallel: {parallel}");
    println!("Curves:   {}", curves.len());
    println!();
    for curve in curves {
        let snr_points = curve
            .snr
            .to_points()
            .map_err(|e| format!("curve {}: {e}", curve.name))?;
        println!("  [{}]", curve.name);
        println!("    type:       {:?}", curve.curve_type);
        match curve.curve_type {
            CurveType::Ldpc => {
                println!(
                    "    base_graph: {}",
                    curve
                        .base_graph
                        .map_or("-".into(), |v| v.number().to_string())
                );
                println!(
                    "    n:          {}",
                    curve.n.map_or("-".into(), |v| v.to_string())
                );
                println!(
                    "    k:          {}",
                    curve.k.map_or("-".into(), |v| v.to_string())
                );
                println!(
                    "    algorithm:  {}",
                    curve.algorithm.map_or("-", LdpcAlgorithm::name)
                );
                if let Some(s) = curve.scale {
                    println!("    scale:      {s}");
                }
            }
            CurveType::Product => {
                println!(
                    "    component:  {}",
                    curve.component.map_or("-", ComponentCode::name)
                );
                if let Some(t) = &curve.turbo {
                    #[cfg(not(feature = "hip"))]
                    if t.requests_gpu() {
                        eprintln!(
                            "Curve {} requests gpu_bcjr. Without the hip feature it would use CPU BCJR.",
                            curve.name
                        );
                    }
                    println!(
                        "    turbo:      iters={}, alpha={}, list={}, queries={}, engine={}",
                        t.chase_config()
                            .map_or(t.max_iterations, |cp| cp.max_iterations),
                        t.alpha,
                        t.list_size,
                        t.max_queries,
                        t.chase_pyndiah
                            .as_ref()
                            .map_or(t.engine.name(), |_| "chase_pyndiah")
                    );
                }
            }
            CurveType::Gldpc => {
                println!(
                    "    variant:    {}",
                    curve.variant.map_or("-", GldpcVariant::name)
                );
                if let Some(sc) = &curve.sogrand {
                    println!(
                        "    sogrand:    list={}, queries={}, even={}",
                        sc.list_size, sc.max_queries, sc.even_code
                    );
                    println!(
                        "    bp_config:  alpha={}, llr_sat={}",
                        sc.alpha, sc.llr_saturation
                    );
                }
            }
        }
        println!(
            "    snr:        {} to {} step {} ({} points)",
            curve.snr.start,
            curve.snr.stop,
            curve.snr.step,
            snr_points.len()
        );
        println!("    min_errors: {}", curve.min_errors);
        println!("    max_frames: {}", curve.max_frames);
        println!(
            "    output:     {}/{}.csv",
            campaign.campaign.output_dir,
            curve.output_settings().0
        );
        println!();
    }
    Ok(())
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    let campaign = match load_campaign(&args.toml_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    let selected: Vec<&CurveConfig> = if args.curves.is_empty() {
        campaign.curve.iter().collect()
    } else {
        campaign
            .curve
            .iter()
            .filter(|c| args.curves.contains(&c.name))
            .collect()
    };

    if selected.is_empty() {
        eprintln!("No matching curves found.");
        if !args.curves.is_empty() {
            let available: Vec<&str> = campaign.curve.iter().map(|c| c.name.as_str()).collect();
            eprintln!("Available curves: {}", available.join(", "));
        }
        std::process::exit(1);
    }

    if args.dry_run {
        if let Err(e) = print_dry_run(&campaign, &selected, args.seed, args.parallel) {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
        return;
    }

    std::fs::create_dir_all(&campaign.campaign.output_dir).unwrap_or_else(|e| {
        panic!(
            "Failed to create output directory '{}': {e}",
            campaign.campaign.output_dir
        )
    });

    // In-flight points finish and the runner exits with status 1 at their boundary.
    let interrupt = Arc::new(AtomicBool::new(false));
    #[cfg(feature = "sim-observability")]
    {
        let interrupt = Arc::clone(&interrupt);
        if let Err(e) = ctrlc::set_handler(move || {
            interrupt.store(true, std::sync::atomic::Ordering::SeqCst);
        }) {
            eprintln!("Error: cannot install the SIGINT handler: {e}");
            std::process::exit(1);
        }
    }

    let total = selected.len();
    for (i, curve) in selected.iter().enumerate() {
        let snr_count = match curve.snr.to_points() {
            Ok(points) => points.len(),
            Err(e) => {
                eprintln!("Error running curve {}: {e}", curve.name);
                std::process::exit(1);
            }
        };
        let type_str = curve.curve_type.name();
        let detail = match curve.curve_type {
            CurveType::Product => curve
                .component
                .map_or(String::new(), |c| format!(", {}", c.name())),
            CurveType::Gldpc => curve
                .variant
                .map_or(String::new(), |v| format!(", {}", v.name())),
            CurveType::Ldpc => curve
                .algorithm
                .map_or(String::new(), |a| format!(", {}", a.name())),
        };
        eprintln!(
            "[{}/{}] Running: {} ({}{}, {} SNR points)",
            i + 1,
            total,
            curve.name,
            type_str,
            detail,
            snr_count,
        );
        let curve_start = std::time::Instant::now();
        let results = match run_curve(
            curve,
            &campaign.campaign.output_dir,
            args.parallel,
            args.seed,
            &interrupt,
        ) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Error running curve {}: {e}", curve.name);
                std::process::exit(1);
            }
        };

        let json_path = format!(
            "{}/{}.json",
            campaign.campaign.output_dir,
            curve.output_settings().0
        );
        results.write_to(Path::new(&json_path));

        let curve_elapsed = curve_start.elapsed();
        let secs = curve_elapsed.as_secs();
        let elapsed_str = if secs >= 3600 {
            format!(
                "{}h{:02}m{:02}s",
                secs / 3600,
                (secs % 3600) / 60,
                secs % 60
            )
        } else if secs >= 60 {
            format!("{}m{:02}s", secs / 60, secs % 60)
        } else {
            format!("{secs}s")
        };
        eprintln!(
            "[{}/{}] Done: {} in {} (CSV + JSON: {}/{}.{{csv,json}})",
            i + 1,
            total,
            curve.name,
            elapsed_str,
            campaign.campaign.output_dir,
            curve.output_settings().0,
        );
    }

    eprintln!(
        "Campaign '{}' complete ({total} curves).",
        campaign.campaign.name
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::test_scratch::scratch;

    const SAMPLE_TOML: &str = r#"
[campaign]
name = "test_campaign"
output_dir = "/tmp/sim_test"

[[curve]]
name = "test_ldpc_nms"
type = "ldpc"
base_graph = 2
n = 256
k = 121
algorithm = "nms"
scale = 0.75
snr = { start = 0.0, stop = 4.0, step = 0.5 }
min_errors = 100
max_frames = 500000

[[curve]]
name = "test_ldpc_sp"
type = "ldpc"
base_graph = 2
n = 256
k = 121
algorithm = "sum_product"
snr = { start = 0.0, stop = 2.0, step = 1.0 }
min_errors = 50
max_frames = 10000

[[curve]]
name = "test_product"
type = "product"
component = "ebch_16_11"
turbo = { max_iterations = 20, alpha = 0.5, list_size = 4, max_queries = 1000000 }
snr = { start = 0.0, stop = 4.0, step = 0.5 }
min_errors = 100
max_frames = 500000

[[curve]]
name = "test_gldpc"
type = "gldpc"
variant = "lentmaier_1024"
snr = { start = 1.0, stop = 3.0, step = 0.5 }
min_errors = 10
max_frames = 1000
"#;

    #[test]
    fn test_parse_campaign_config() {
        let config: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        assert_eq!(config.campaign.name, "test_campaign");
        assert_eq!(config.campaign.output_dir, "/tmp/sim_test");
        assert_eq!(config.curve.len(), 4);

        let ldpc = &config.curve[0];
        assert_eq!(ldpc.name, "test_ldpc_nms");
        assert_eq!(ldpc.curve_type, CurveType::Ldpc);
        assert_eq!(ldpc.base_graph, Some(NrBaseGraph::Bg2));
        assert_eq!(ldpc.n, Some(256));
        assert_eq!(ldpc.k, Some(121));
        assert_eq!(ldpc.algorithm, Some(LdpcAlgorithm::NormalizedMinSum));
        assert_eq!(ldpc.scale, Some(0.75));
        assert_eq!(ldpc.min_errors, 100);
        assert_eq!(ldpc.max_frames, 500000);

        let sp = &config.curve[1];
        assert_eq!(sp.curve_type, CurveType::Ldpc);
        assert_eq!(sp.algorithm, Some(LdpcAlgorithm::SumProduct));
        assert!(sp.scale.is_none());

        let prod = &config.curve[2];
        assert_eq!(prod.curve_type, CurveType::Product);
        assert_eq!(prod.component, Some(ComponentCode::Ebch16x11));
        let turbo = prod.turbo.as_ref().unwrap();
        assert_eq!(turbo.max_iterations, 20);
        assert!((turbo.alpha - 0.5).abs() < f32::EPSILON);
        assert_eq!(turbo.list_size, 4);
        assert_eq!(turbo.max_queries, 1_000_000);
        assert_eq!(turbo.engine, ComponentEngine::Sogrand);

        let gldpc = &config.curve[3];
        assert_eq!(gldpc.curve_type, CurveType::Gldpc);
        assert_eq!(gldpc.variant, Some(GldpcVariant::Lentmaier1024));
    }

    #[test]
    fn unknown_campaign_keys_name_the_file_key_and_location() {
        let root = scratch("gf2-unknown-campaign-key");
        let path = root.join("campaign.toml");
        let path = path.to_str().unwrap();
        for (part, replacement) in [
            ("[campaign]", "typo = true\n[campaign]"),
            ("[campaign]", "[campaign]\ntypo = true"),
            ("[[curve]]", "[[curve]]\ntypo = true"),
            ("snr = {", "snr = { typo = true,"),
            ("turbo = {", "turbo = { typo = true,"),
            ("turbo = {", "turbo = { chase_pyndiah = { typo = true },"),
            ("scale = 0.75", "channel = { kind = 'awgn', typo = true }"),
            (
                "min_errors = 10\n",
                "sogrand = { list_size = 1, max_queries = 2, typo = true }\nmin_errors = 10\n",
            ),
        ] {
            let text = SAMPLE_TOML.replacen(part, replacement, 1);
            let (before, _) = text.split_once("typo").unwrap();
            let line = before.split('\n').count();
            let column = before.rsplit('\n').next().unwrap().len() + 1;
            std::fs::write(path, &text).unwrap();
            let error = load_campaign(path).unwrap_err();
            assert!(error.contains(path) && error.contains("`typo`"), "{error}");
            assert!(
                error.contains(&format!("line {line}, column {column}")),
                "{error}"
            );
        }
    }

    /// A worker's decoder that resolves to another engine stops the sweep. The
    /// finished point stays and the point in progress leaves nothing. A resume
    /// on the other engine is refused, and one on the first engine equals an
    /// uninterrupted sweep.
    #[cfg(feature = "sim-observability")]
    #[test]
    fn an_engine_change_stops_the_sweep_and_leaves_it_resumable() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let turbo: TurboConfig = toml::from_str(
            "max_iterations = 2\nalpha = 0.5\nlist_size = 1\nmax_queries = 1\nengine = 'bcjr'",
        )
        .unwrap();
        let component = ExtendedBchComponent::ebch_16_11;
        let decoder = product_decoder(component(), &turbo, turbo.engine).unwrap();
        let identity = decoder.identity.to_string();
        let [cpu, gpu] = [ComponentEngine::Bcjr, ComponentEngine::GpuBcjr];
        // One frame per point, so each point builds one decoder. `bcjr` stands
        // in for the GPU: every decoder reports `engine`, except that decoder
        // `failing` reports the other one.
        let sweep = |dir: &Path, engine: ComponentEngine, failing: usize| {
            let config = SimulationConfig {
                eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0), EbN0Db(2.0)],
                min_errors: 1,
                max_frames: 1,
                link: Some(LinkIdentity::new(
                    identity_part("product".into()),
                    (&BpskAwgnChannel).into(),
                    identity_part(identity.replace(cpu.name(), engine.name())),
                )),
                rng_seed: Some(3),
                output_path: Some(dir.join("sweep.csv")),
                checkpoint_dir: Some(dir.join("checkpoints")),
                ..SimulationConfig::quick_test()
            };
            let built = AtomicUsize::new(0);
            run_product_frame_parallel(
                ProductCode::new(component()),
                || {
                    let mut decoder = product_decoder(component(), &turbo, turbo.engine)?;
                    let fails = built.fetch_add(1, Ordering::Relaxed) == failing;
                    decoder.engine = if fails == (engine == cpu) { gpu } else { cpu };
                    Ok(decoder)
                },
                engine,
                NonZeroUsize::new(1),
                &BpskAwgnChannel,
                &config,
            )
        };
        let csv = |dir: &Path| std::fs::read_to_string(dir.join("sweep.csv")).unwrap();
        let files = |dir: &Path| -> Vec<_> {
            [
                "sweep.csv",
                "checkpoints/config_hash.txt",
                "checkpoints/snr_0000.json",
            ]
            .map(|file| std::fs::read(dir.join(file)).ok())
            .into()
        };
        let checkpoint_names = |dir: &Path| -> Vec<_> {
            let entries = std::fs::read_dir(dir.join("checkpoints")).unwrap();
            let mut names: Vec<_> = entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        for (engine, other) in [(gpu, cpu), (cpu, gpu)] {
            let whole = scratch("gf2-engine-whole");
            sweep(whole.path(), engine, usize::MAX).unwrap();
            let whole = csv(whole.path());
            for kept in ["both", "csv", "checkpoints"] {
                let dir = scratch("gf2-engine-stop");
                let path = dir.path();
                let stopped = std::panic::catch_unwind(|| sweep(path, engine, 1));
                let stopped = stopped.err().unwrap();
                let message = stopped.downcast_ref::<String>().unwrap();
                let (engine_name, other_name) = (engine.name(), other.name());
                for text in [
                    "1 dB".to_owned(),
                    format!("requested {engine_name} "),
                    format!("resolved to {other_name}. The finished points are on disk"),
                ] {
                    assert!(message.contains(&text), "{text}: {message}");
                }
                let rows: Vec<_> = whole.lines().take(2).collect();
                assert_eq!(csv(path).lines().collect::<Vec<_>>(), rows);
                assert_eq!(checkpoint_names(path), ["config_hash.txt", "snr_0000.json"]);

                match kept {
                    "csv" => std::fs::remove_dir_all(path.join("checkpoints")).unwrap(),
                    "checkpoints" => std::fs::remove_file(path.join("sweep.csv")).unwrap(),
                    _ => {}
                }
                let stored = files(path);
                let refused = sweep(path, other, usize::MAX).err().unwrap();
                for text in [
                    format!("decoder:\n    stored:    turbo {engine_name} "),
                    format!("requested: turbo {other_name} "),
                ] {
                    assert!(refused.contains(&text), "{kept}, {text}: {refused}");
                }
                assert!(files(path) == stored, "{kept}: files changed");

                sweep(path, engine, usize::MAX).unwrap();
                assert_eq!(csv(path), whole, "{kept}");
            }
        }
    }

    #[test]
    fn chase_output_uses_the_effective_decoder_settings() {
        let dir = scratch("gf2-cp-resume");
        let mut campaign: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let curve = &mut campaign.curve[2];
        curve.checkpoint_dir = Some(dir.path().into());
        let ordinary = curve.output_settings().0;
        let old = dir.path().join(format!("{ordinary}.csv"));
        std::fs::write(&old, "prior data").unwrap();
        let turbo = curve.turbo.as_mut().unwrap();
        assert_eq!(build_turbo_decoder_config(turbo).max_iterations, 20);
        turbo.chase_pyndiah = Some(ChasePyndiahToml {
            p: None,
            max_iterations: None,
        });
        let default = curve.output_settings().0;
        assert_ne!(default, ordinary);
        let p = ChasePyndiahConfig::default().p;
        for (positions, iterations) in [(p, 20), (p + 1, 20), (p, 7), (p, 0)] {
            curve.turbo.as_mut().unwrap().chase_pyndiah = Some(ChasePyndiahToml {
                p: Some(positions),
                max_iterations: Some(iterations),
            });
            let expected = format!("{ordinary}.chase-p{positions}-i{iterations}");
            assert_eq!(curve.output_settings().0, expected);
            assert_eq!(expected == default, positions == p && iterations == 20);
            let config = build_sim_config(curve, dir.path().to_str().unwrap(), 42).unwrap();
            assert_eq!(config.max_decoder_iterations, iterations);
            assert_eq!(
                config.output_path.unwrap(),
                dir.path().join(format!("{expected}.csv"))
            );
            assert_eq!(config.checkpoint_dir.unwrap(), dir.path().join(expected));
        }
        assert_eq!(std::fs::read_to_string(old).unwrap(), "prior data");
    }

    #[test]
    fn chase_output_collision_is_rejected_before_execution() {
        let dir = scratch("gf2-cp-collision");
        let file = dir.path().join("campaign.toml");
        let input = SAMPLE_TOML
            .replace("test_ldpc_sp", "test_product.chase-p3-i20")
            .replace("turbo = {", "turbo = { chase_pyndiah = { p = 3 },");
        std::fs::write(&file, input).unwrap();
        assert!(load_campaign(file.to_str().unwrap())
            .unwrap_err()
            .contains("duplicate curve output"));
    }

    #[test]
    fn chase_campaigns_construct_chase_decoders() {
        use tuning_campaign_support::repository::{locate_live, repository_root};

        fn check<C: gf2_coding::product::ProductComponent + Clone + 'static>(
            component: C,
            mut turbo: TurboConfig,
            p: usize,
        ) {
            assert_eq!(turbo.engine, ComponentEngine::Sogrand);
            assert_eq!(turbo.chase_pyndiah.as_ref().unwrap().p, Some(p));
            drop(product_decoder(component.clone(), &turbo, turbo.engine).unwrap());
            // Only SOGRAND requires a list. Removing the override must restore that check.
            turbo.list_size = 0;
            drop(product_decoder(component.clone(), &turbo, turbo.engine).unwrap());
            turbo.chase_pyndiah = None;
            assert!(product_decoder(component, &turbo, turbo.engine)
                .err()
                .unwrap()
                .contains("list_size"));
        }

        let root = repository_root().unwrap();
        for (name, component) in [
            ("test_cp_ebch.toml", ComponentCode::Ebch16x11),
            ("test_cp_drm_p5.toml", ComponentCode::Drm32x21),
        ] {
            let path = root.join(locate_live(&root, name, |_| true).unwrap());
            let config = load_campaign(path.to_str().unwrap()).unwrap();
            let [curve]: [_; 1] = config.curve.try_into().unwrap();
            assert_eq!(curve.curve_type, CurveType::Product);
            assert_eq!(curve.component, Some(component));
            let turbo = curve.turbo.unwrap();
            assert_eq!(turbo.chase_config().unwrap().max_iterations, 20);
            match component {
                ComponentCode::Ebch16x11 => check(ExtendedBchComponent::ebch_16_11(), turbo, 3),
                ComponentCode::Drm32x21 => check(DrmCode::drm_32_21(), turbo, 5),
                _ => unreachable!(),
            }
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn test_frame_chunk_override_must_be_nonzero() {
        let config = SAMPLE_TOML.replace(
            "max_iterations = 20, alpha = 0.5",
            "max_iterations = 20, frames_per_worker_chunk = 0, alpha = 0.5",
        );
        assert!(toml::from_str::<CampaignConfig>(&config).is_err());
    }

    #[cfg(not(feature = "parallel"))]
    #[test]
    fn frame_chunk_override_requires_parallel_build() {
        let path = tempfile::NamedTempFile::new().unwrap();
        let config = SAMPLE_TOML.replace(
            "max_iterations = 20, alpha = 0.5",
            "max_iterations = 20, frames_per_worker_chunk = 3, alpha = 0.5",
        );
        std::fs::write(path.path(), config).unwrap();
        let error = load_campaign(path.path().to_str().unwrap()).unwrap_err();
        assert!(error.contains("frames_per_worker_chunk"), "{error}");
    }

    #[test]
    fn snr_range_points_equal_their_written_decimals() {
        let ranges: [(f64, f64, f64, &[&str]); 7] = [
            (0.0, 2.0, 0.5, &["0", "0.5", "1", "1.5", "2"]),
            (3.0, 3.0, 0.5, &["3"]),
            (1.0, 1.35, 0.1, &["1", "1.1", "1.2", "1.30"]),
            (-0.3, 0.1, 0.1, &["-0.3", "-0.2", "-0.1", "0", "0.1"]),
            (0.0, 0.0015, 0.0005, &["0", "0.0005", "0.001", "0.0015"]),
            (0.3333, 1.0, 0.5, &["0.3333", "0.8333"]),
            (1.0, 0.0, 0.5, &[]),
        ];
        for (start, stop, step, expected) in ranges {
            let points = SnrRange { start, stop, step }.to_points().unwrap();
            let bits: Vec<u64> = points.iter().map(|p| p.0.to_bits()).collect();
            let written = |text: &&str| text.parse::<f64>().unwrap().to_bits();
            let expected: Vec<u64> = expected.iter().map(written).collect();
            assert_eq!(bits, expected, "{points:?}");
        }
    }

    #[test]
    fn an_snr_range_that_cannot_be_expanded_is_an_error() {
        let cases = [
            (0.0, 4.0, 0.0, "step"),
            (0.0, 4.0, -0.5, "step"),
            (0.0, 4.0, f64::NAN, "step"),
            (f64::NAN, 4.0, 0.5, "finite"),
            (0.0, f64::INFINITY, 0.5, "finite"),
            (0.0, 1e300, 0.5, "decimals"),
        ];
        for (start, stop, step, expected) in cases {
            let error = SnrRange { start, stop, step }.to_points().unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn test_resolve_algorithm_nms() {
        let alg = resolve_algorithm(LdpcAlgorithm::NormalizedMinSum, Some(0.8)).unwrap();
        match alg {
            DecoderAlgorithm::NormalizedMinSum(s) => assert!((s - 0.8).abs() < f32::EPSILON),
            _ => panic!("expected NormalizedMinSum"),
        }
    }

    #[test]
    fn test_resolve_algorithm_nms_default_scale() {
        let alg = resolve_algorithm(LdpcAlgorithm::NormalizedMinSum, None).unwrap();
        match alg {
            DecoderAlgorithm::NormalizedMinSum(s) => assert!((s - 0.75).abs() < f32::EPSILON),
            _ => panic!("expected NormalizedMinSum"),
        }
    }

    #[test]
    fn test_resolve_algorithm_sum_product() {
        let alg = resolve_algorithm(LdpcAlgorithm::SumProduct, None).unwrap();
        assert!(matches!(alg, DecoderAlgorithm::SumProduct));
    }

    #[test]
    fn test_resolve_algorithm_min_sum() {
        let alg = resolve_algorithm(LdpcAlgorithm::MinSum, None).unwrap();
        assert!(matches!(alg, DecoderAlgorithm::MinSum));
    }

    #[test]
    fn test_resolve_algorithm_offset_ms() {
        let alg = resolve_algorithm(LdpcAlgorithm::OffsetMinSum, Some(0.3)).unwrap();
        match alg {
            DecoderAlgorithm::OffsetMinSum(b) => assert!((b - 0.3).abs() < f32::EPSILON),
            _ => panic!("expected OffsetMinSum"),
        }
    }

    #[test]
    fn test_resolve_algorithm_offset_ms_missing_scale() {
        let result = resolve_algorithm(LdpcAlgorithm::OffsetMinSum, None);
        assert!(result.is_err());
    }

    /// Parses `SAMPLE_TOML` with `part` replaced.
    fn parse_with(part: &str, replacement: &str) -> Result<CampaignConfig, String> {
        assert!(SAMPLE_TOML.contains(part), "{part}");
        toml::from_str(&SAMPLE_TOML.replacen(part, replacement, 1)).map_err(|e| e.to_string())
    }

    #[test]
    fn an_unknown_value_or_turbo_key_is_a_parse_error_that_names_it() {
        for (part, replacement, named) in [
            ("\"nms\"", "\"foo\"", "foo"),
            ("\"ebch_16_11\"", "\"foo\"", "foo"),
            ("\"lentmaier_1024\"", "\"foo\"", "foo"),
            ("scale = 0.75", "channel = { kind = \"foo\" }", "foo"),
            ("turbo = {", "turbo = { engine = \"foo\",", "foo"),
            ("turbo = {", "turbo = { use_bcjr = true,", "use_bcjr"),
            (
                "turbo = {",
                "turbo = { use_gpu_bcjr = true,",
                "use_gpu_bcjr",
            ),
        ] {
            let error = parse_with(part, replacement).unwrap_err();
            assert!(error.contains(&format!("`{named}`")), "{error}");
        }
    }

    #[test]
    fn test_build_sim_config() {
        let config: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let curve = &config.curve[0];
        let sim = build_sim_config(curve, "/tmp/out", 123).unwrap();
        assert_eq!(sim.eb_n0_points_db.len(), 9);
        assert_eq!(sim.min_errors, 100);
        assert_eq!(sim.max_frames, 500000);
        assert_eq!(sim.rng_seed, Some(123));
        assert_eq!(
            sim.output_path.as_ref().unwrap().to_str().unwrap(),
            "/tmp/out/test_ldpc_nms.csv"
        );
    }

    #[test]
    fn test_run_curve_crc_25_15_product() {
        let config: CampaignConfig = toml::from_str(
            r#"
[campaign]
name = "crc_curve_test"
output_dir = "/tmp/ignored"

[[curve]]
name = "crc_25_15_smoke"
type = "product"
component = "crc_25_15"
turbo = { max_iterations = 1, alpha = 0.5, list_size = 1, max_queries = 1000 }
snr = { start = 4.0, stop = 4.0, step = 0.5 }
min_errors = 1
max_frames = 1
"#,
        )
        .unwrap();

        let output_dir = scratch("gf2-sim-runner-crc");

        let results = run_curve(
            &config.curve[0],
            output_dir.to_str().unwrap(),
            false,
            123,
            &Default::default(),
        )
        .unwrap();

        assert_eq!(results.points.len(), 1);
        assert!(results.points[0].ber.is_finite());
        assert!(results.points[0].bler.is_finite());
        let csv = std::fs::read_to_string(output_dir.join("crc_25_15_smoke.csv")).unwrap();
        assert_eq!(csv.lines().count(), 1 + results.points.len());
        assert!(csv.starts_with("eb_n0_db"));
    }

    #[test]
    fn an_ldpc_curve_no_lifting_size_serves_is_an_error() {
        let mut campaign: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let curve = &mut campaign.curve[0];
        (curve.base_graph, curve.n, curve.k) = (Some(NrBaseGraph::Bg1), Some(26_000), Some(8_448));
        let result = run_curve(
            &campaign.curve[0],
            &campaign.campaign.output_dir,
            false,
            1,
            &Default::default(),
        );
        assert!(result.err().unwrap().contains("25344"));
    }

    #[test]
    fn a_base_graph_other_than_1_or_2_fails_to_parse() {
        for number in ["0", "3"] {
            let replaced =
                SAMPLE_TOML.replacen("base_graph = 2", &format!("base_graph = {number}"), 1);
            let error = toml::from_str::<CampaignConfig>(&replaced)
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains(&format!("`base_graph` must be 1 or 2, got {number}")),
                "{error}"
            );
        }
    }

    /// Each case replaces one part of a runnable curve, named by its index in
    /// `SAMPLE_TOML`, and names the text its error contains.
    #[test]
    fn a_curve_value_out_of_range_is_an_error() {
        const LDPC: usize = 0;
        const PRODUCT: usize = 2;
        const GLDPC: usize = 3;
        let turbo = "turbo = { max_iterations = 20, alpha = 0.5, list_size = 4,";
        let variant = "variant = \"lentmaier_1024\"";
        let sogrand =
            |fields: &str| format!("{variant}\nsogrand = {{ max_queries = 9, {fields} }}");
        let rician = |k: &str, block: &str, taps: &str| {
            format!(
                "channel = {{ kind = \"rician\", k_factor = {k}, \
                 coherence_block = {block}, taps = {taps} }}\n"
            )
        };
        let on = |curve: &str, channel: String| format!("{channel}{curve}");
        let (nms, ebch) = ("algorithm = \"nms\"", "component = \"ebch_16_11\"");
        let scaled_nms = "algorithm = \"nms\"\nscale = 0.75";
        let sample_product = format!("{ebch}\n{turbo}");
        let cases: Vec<(usize, &str, String, &str)> = vec![
            (LDPC, "n = 256", "n = 121".into(), "`n`"),
            (LDPC, "n = 256", "n = 100".into(), "`n`"),
            (LDPC, "scale = 0.75", "scale = 0.0".into(), "scale"),
            (LDPC, "scale = 0.75", "scale = 1.5".into(), "scale"),
            (LDPC, "scale = 0.75", "scale = nan".into(), "scale"),
            (
                LDPC,
                scaled_nms,
                "algorithm = \"offset_ms\"\nscale = -0.1".into(),
                "scale",
            ),
            (LDPC, "step = 0.5", "step = 0.0".into(), "step"),
            (LDPC, nms, on(nms, rician("-1.0", "64", "2")), "k_factor"),
            (LDPC, nms, on(nms, rician("inf", "64", "2")), "k_factor"),
            (
                LDPC,
                nms,
                on(nms, rician("5.0", "0", "2")),
                "coherence_block",
            ),
            (LDPC, nms, on(nms, rician("5.0", "64", "0")), "taps"),
            (
                LDPC,
                nms,
                on(nms, rician("5.0", "4611686018427387904", "4")),
                "taps",
            ),
            (LDPC, nms, on(nms, rician("5.0", "63", "2")), "256"),
            (PRODUCT, ebch, on(ebch, rician("5.0", "127", "1")), "256"),
            (
                GLDPC,
                variant,
                on(variant, rician("5.0", "64", "2")),
                "1024",
            ),
            (
                PRODUCT,
                ebch,
                on("component = \"crc_25_15\"", rician("5.0", "512", "1")),
                "625",
            ),
            (
                PRODUCT,
                turbo,
                turbo.replace("size = 4", "size = 0"),
                "list_size",
            ),
            (PRODUCT, turbo, turbo.replace("0.5", "nan"), "alpha"),
            (
                PRODUCT,
                turbo,
                format!("{turbo} alpha_final = inf,"),
                "alpha_final",
            ),
            (
                PRODUCT,
                turbo,
                format!("{turbo} extrinsic_clamp = -1.0,"),
                "extrinsic_clamp",
            ),
            (
                PRODUCT,
                &sample_product,
                format!("component = \"ebch_64_57\"\n{turbo} chase_pyndiah = {{ p = 64 }},"),
                "p = 64",
            ),
            (GLDPC, variant, sogrand("list_size = 0"), "list_size"),
            (
                GLDPC,
                variant,
                sogrand("list_size = 1, alpha = nan"),
                "alpha",
            ),
            (
                GLDPC,
                variant,
                sogrand("list_size = 1, llr_saturation = -1.0"),
                "llr_saturation",
            ),
        ];
        let output_dir = scratch("gf2-sim-runner-out-of-range");
        for (index, part, replacement, expected) in cases {
            let mut parts: Vec<String> = SAMPLE_TOML.split("[[curve]]").map(String::from).collect();
            let sample = &mut parts[index + 1];
            assert!(sample.contains(part), "{part}");
            *sample = sample.replacen(part, &replacement, 1);
            let campaign: CampaignConfig = toml::from_str(&parts.join("[[curve]]")).unwrap();
            for parallel in [false, true] {
                let result = run_curve(
                    &campaign.curve[index],
                    output_dir.to_str().unwrap(),
                    parallel,
                    1,
                    &Default::default(),
                );
                let error = result.err().unwrap();
                assert!(error.contains(expected), "{replacement}: {error}");
            }
        }
    }

    #[test]
    fn product_reports_queries_only_when_the_decoder_counts_them() {
        let turbo = "turbo = { max_iterations = 2, alpha = 0.5, list_size = 2, max_queries = 200";
        for (extra, counts_queries) in [
            ("", true),
            (", engine = \"bcjr\"", false),
            (", chase_pyndiah = {}", false),
        ] {
            let campaign: CampaignConfig = toml::from_str(&format!(
                "campaign = {{ name = \"queries\", output_dir = \"ignored\" }}\n\
                 [[curve]]\nname = \"queries\"\ntype = \"product\"\n\
                 component = \"ebch_16_11\"\n{turbo}{extra} }}\n\
                 snr = {{ start = 4.0, stop = 4.0, step = 1.0 }}\n\
                 min_errors = 5\nmax_frames = 2\n"
            ))
            .unwrap();
            for parallel in [false, true] {
                let output_dir = scratch("gf2-sim-runner-queries");
                let results = run_curve(
                    &campaign.curve[0],
                    output_dir.to_str().unwrap(),
                    parallel,
                    42,
                    &Default::default(),
                )
                .unwrap();
                let point = &results.points[0];
                assert!(point.avg_iterations.unwrap() >= 1.0);
                if counts_queries {
                    assert!(point.avg_queries_per_bit.unwrap() > 0.0);
                } else {
                    assert_eq!(point.avg_queries_per_bit, None, "{extra}");
                }
            }
        }
    }

    #[test]
    fn a_rician_product_curve_runs_every_point() {
        let toml_str = r#"
[campaign]
name = "rician_sanity"
output_dir = "/tmp/ignored"

[[curve]]
name = "rician_sanity"
type = "product"
component = "ebch_16_11"
turbo = { max_iterations = 2, alpha = 0.5, list_size = 2, max_queries = 200 }
channel = { kind = "rician", k_factor = 5.0, coherence_block = 128, taps = 4 }
snr = { start = 2.0, stop = 8.0, step = 3.0 }
min_errors = 5
max_frames = 4
"#;
        let config: CampaignConfig = toml::from_str(toml_str).unwrap();

        let output_dir = scratch("gf2-sim-runner-rician");

        let results = run_curve(
            &config.curve[0],
            output_dir.to_str().unwrap(),
            false,
            42,
            &Default::default(),
        )
        .unwrap();

        assert_eq!(results.points.len(), 3);
        assert!(results.points.iter().all(|point| point.num_frames == 4));
    }

    #[test]
    fn test_build_channel_rician_parameters() {
        let toml_str = r#"
kind = "rician"
k_factor = 5.0
coherence_block = 128
taps = 4
"#;
        let ch: ChannelToml = toml::from_str(toml_str).unwrap();
        assert_eq!(ch.kind, ChannelKind::Rician);
        assert_eq!(ch.k_factor, Some(5.0));
        assert_eq!(ch.coherence_block, Some(128));
        assert_eq!(ch.taps, Some(4));

        let chan = build_channel(Some(&ch)).unwrap();
        assert!(matches!(chan, AnyChannel::Rician(..)));
    }

    #[test]
    fn test_build_channel_default_awgn() {
        let chan = build_channel(None).unwrap();
        assert!(matches!(chan, AnyChannel::Awgn(_)));
    }

    #[test]
    fn test_curve_filter_all() {
        let config: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let filter: Vec<String> = vec![];
        let selected: Vec<&CurveConfig> = if filter.is_empty() {
            config.curve.iter().collect()
        } else {
            config
                .curve
                .iter()
                .filter(|c| filter.contains(&c.name))
                .collect()
        };
        assert_eq!(selected.len(), 4);
    }

    #[test]
    fn test_curve_filter_specific() {
        let config: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let filter = ["test_ldpc_nms".to_string(), "test_gldpc".to_string()];
        let selected: Vec<&CurveConfig> = config
            .curve
            .iter()
            .filter(|c| filter.contains(&c.name))
            .collect();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].name, "test_ldpc_nms");
        assert_eq!(selected[1].name, "test_gldpc");
    }

    #[test]
    fn test_curve_filter_no_match() {
        let config: CampaignConfig = toml::from_str(SAMPLE_TOML).unwrap();
        let filter = ["nonexistent".to_string()];
        let selected: Vec<&CurveConfig> = config
            .curve
            .iter()
            .filter(|c| filter.contains(&c.name))
            .collect();
        assert!(selected.is_empty());
    }

    #[cfg(feature = "parallel")]
    fn frame_parallel_points(
        threads: usize,
        frames_per_worker_chunk: Option<NonZeroUsize>,
    ) -> SimulationResults {
        let turbo_cfg: TurboConfig =
            toml::from_str("max_iterations = 4\nalpha = 0.5\nlist_size = 4\nmax_queries = 1000")
                .unwrap();
        let config = SimulationConfig {
            eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0)],
            min_errors: 5,
            max_frames: 4000,
            max_decoder_iterations: 4,
            link: None,
            rng_seed: Some(7),
            output_path: None,
            checkpoint_dir: None,
            tracing_log_path: None,
            heartbeat_every_frames: None,
            interrupt: Default::default(),
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            run_product_frame_parallel(
                ProductCode::new(ExtendedBchComponent::ebch_16_11()),
                || {
                    product_decoder(
                        ExtendedBchComponent::ebch_16_11(),
                        &turbo_cfg,
                        turbo_cfg.engine,
                    )
                },
                turbo_cfg.engine,
                frames_per_worker_chunk,
                &BpskAwgnChannel,
                &config,
            )
            .unwrap()
        })
    }

    /// A component with more parity checks than the BCJR trellis holds.
    #[test]
    fn a_decoder_that_cannot_be_built_is_an_error_of_the_curve() {
        let component = CrcCode::new(50, 28, (1 << 22) | 1).unwrap();
        let turbo_cfg: TurboConfig = toml::from_str(
            "max_iterations = 1\nalpha = 0.5\nlist_size = 1\nmax_queries = 1\nengine = \"bcjr\"",
        )
        .unwrap();
        let config = SimulationConfig {
            eb_n0_points_db: vec![EbN0Db(0.0)],
            min_errors: 1,
            max_frames: 1,
            max_decoder_iterations: 1,
            link: None,
            rng_seed: Some(1),
            output_path: None,
            checkpoint_dir: None,
            tracing_log_path: None,
            heartbeat_every_frames: None,
            interrupt: Default::default(),
        };
        for parallel in [false, true] {
            let result = run_product(
                component.clone(),
                ProductCurve {
                    name: "wide",
                    turbo: &turbo_cfg,
                    link: &|_| None,
                    channel: &AnyChannel::Awgn(BpskAwgnChannel),
                    config: config.clone(),
                    parallel,
                },
            );
            assert!(result.err().unwrap().contains("22"), "parallel: {parallel}");
        }
    }

    #[test]
    fn frame_parallel_without_seed_draws_fresh_rng_stream() {
        struct RngProbeChannel(std::sync::Mutex<Vec<[u64; 4]>>);

        impl ChannelModel for RngProbeChannel {
            fn transmit_and_demodulate<R: rand::Rng>(
                &self,
                bits: &gf2_core::BitVec,
                eb_n0_db: EbN0Db,
                rate: f64,
                rng: &mut R,
            ) -> Vec<gf2_coding::llr::Llr> {
                self.0.lock().unwrap().push(rng.gen());
                BpskAwgnChannel.transmit_and_demodulate(bits, eb_n0_db, rate, rng)
            }
        }

        let turbo_cfg: TurboConfig =
            toml::from_str("max_iterations = 1\nalpha = 0.5\nlist_size = 1\nmax_queries = 100")
                .unwrap();
        let probe = |seed, trace| {
            let channel = RngProbeChannel(std::sync::Mutex::new(Vec::new()));
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(0.0)];
            config.max_frames = 1;
            config.rng_seed = seed;
            config.tracing_log_path = trace;
            run_product_frame_parallel(
                ProductCode::new(ExtendedBchComponent::ebch_16_11()),
                || {
                    product_decoder(
                        ExtendedBchComponent::ebch_16_11(),
                        &turbo_cfg,
                        turbo_cfg.engine,
                    )
                },
                turbo_cfg.engine,
                None,
                &channel,
                &config,
            )
            .unwrap();
            let words = channel.0.into_inner().unwrap();
            assert_eq!(words.len(), 1);
            words[0]
        };
        let fixed = probe(Some(0xDEAD_BEEF), None);
        assert_eq!(fixed, probe(Some(0xDEAD_BEEF), None));
        let first = probe(None, None);
        assert_ne!(first, fixed, "None must not select the fixed fallback seed");
        assert_ne!(
            first,
            probe(None, None),
            "None must draw a fresh stream per run"
        );
        #[cfg(feature = "sim-observability")]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("trace.jsonl");
            let words = probe(None, Some(path.clone()));
            let log = std::fs::read_to_string(path).unwrap();
            let start = log
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .find(|v| v["fields"]["event_type"] == "campaign_start")
                .unwrap();
            let seed = start["fields"]["seed"].as_u64().unwrap();
            assert_eq!(words, probe(Some(seed), None));
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn frame_parallel_results_are_identical_across_worker_counts() {
        let reference = frame_parallel_points(1, None);
        assert!(reference.points.iter().all(|p| p.num_frame_errors >= 5));
        let reference_json = reference.to_json();
        for (threads, chunk) in [(1, Some(7)), (2, None), (4, Some(7)), (8, Some(1))] {
            let results = frame_parallel_points(threads, chunk.and_then(NonZeroUsize::new));
            assert_eq!(
                reference_json,
                results.to_json(),
                "{threads} workers, {chunk:?} frames per worker"
            );
        }
    }
}

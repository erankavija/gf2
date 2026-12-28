//! Runs the pinned eBCH(128,64,22) OSD reference campaign (BI-AWGN, BPSK, rate
//! 1/2, BER versus Eb/N0 in dB) through [`osd_ebch::osd_campaign`]: an order-2
//! target and an order-1 control on the seven `@/citation/Fossorier1994`
//! abscissas.
//!
//! # Options
//!
//! `--max-samples` is an additional per-invocation sample bound. Reaching it
//! records an interrupted cell so a later invocation can continue from the
//! durable counters. `--target-block-errors` is the cumulative independent
//! block-error target for a cell; reaching it records a completed cell.
//!
//! `--workers` sets how many blocks are decoded concurrently. Every block
//! draws from its own reserved region of the cell's ChaCha20 stream, keyed on
//! the block index alone; `tests/ebch_osd_campaign_cli.rs`
//! (`worker_count_is_recorded_provenance_and_leaves_cell_evidence_unchanged`)
//! compares the cell evidence across worker counts.

#![deny(unsafe_code)]
#![warn(missing_docs)]

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gf2_coding::bch::encode::SystematicLayout;
use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
use gf2_coding::bch::LayoutView;
use gf2_coding::osd::{GeneratorMatrixOsdDecoder, OsdConfig};
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel};
use gf2_coding::traits::block::{BlockCode, BlockEncoder};
use gf2_coding::transform::Extended;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::gf2m::Gf2mField;
use gf2_core::{BitMatrix, BitVec};
use rand08::Rng;
use rand_chacha08::ChaCha20Rng;

use experiments_common::{publish_atomic, CpuIdentity, GitRevision, RngAlgorithm, Sha256Digest};
use osd_ebch::osd_campaign::ArtifactIdentity;
use osd_ebch::osd_campaign::{
    BinomialIntervalMethod, BinomialIntervalSpec, OsdBlockContext, OsdBlockOutcome, OsdBlockStream,
    OsdCampaign, OsdCampaignError, OsdCampaignProvenance, OsdCell, OsdCellId, OsdWorkCounters,
};
use osd_ebch::provenance::{Availability, Provenance};

const PINNED_EB_N0_DB: [f64; 7] = [1.55, 2.22, 3.01, 3.47, 3.98, 4.56, 5.23];
const ORDER_2_DIGITIZATION_PRECISION: [f64; 7] = [0.1, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
const ORDER_1_DIGITIZATION_PRECISION: [f64; 7] = [0.1; 7];
const DEFAULT_SEED: u64 = 0xC832_2EFF;
const DEFAULT_MAX_SAMPLES: u64 = 100_000;
const DEFAULT_TARGET_BLOCK_ERRORS: u64 = 100;

const USAGE: &str = "Usage: ebch_osd_awgn_campaign --checkpoint PATH --receipt PATH [OPTIONS]

Build with experiments/osd-ebch/build_campaign.py and keep the adjacent
.build.json record with the executable when moving it.

Pinned campaign:
  eBCH(128,64,22), BI-AWGN/BPSK, rate 1/2, BER vs Eb/N0 (dB)
  order-1 internal controls run before order-2 Fossorier targets
  cells: Eb/N0 = 1.55, 2.22, 3.01, 3.47, 3.98, 4.56, 5.23 dB

Options:
  --checkpoint PATH       Protocol checkpoint/progress output path (required)
  --receipt PATH           Versioned JSON receipt output path (required)
  --seed U64               Campaign root seed [default: 0xC8322EFF]
  --max-samples N         Additional samples per cell invocation [default: 100000]
  --target-block-errors N Cumulative block errors per cell [default: 100]
  --workers N             Concurrent block evaluators [default: available parallelism]
  --help                  Show this message

Worker count affects throughput only: results are byte-identical at any
worker count, and the resolved value is recorded in the receipt's invocation
argument vector.

OSD list and tie policy:
  ascending Hamming weight over the MRI positions, then lexicographic
  ascending zero-based indices within a weight; source-undefined reliability
  ties use ascending original coordinate index, and source-undefined distance
  ties retain the first generated candidate (implementation decisions).

The experiment owns the versioned receipt schema, block-sampled confidence
intervals, deterministic cell seeds, checkpoint validation, and resume history.";

#[derive(Debug)]
struct Args {
    checkpoint: PathBuf,
    receipt: PathBuf,
    seed: u64,
    max_samples: u64,
    target_block_errors: u64,
    workers: NonZeroUsize,
    invocation: Vec<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The pinned eBCH(128,64,22) code: the binary BCH(127,64) code with designed
/// distance 21 over GF(2^7) with primitive polynomial `x^7 + x + 1` (`0x83`),
/// presented as `[message | parity]` with both blocks in descending degree
/// order, extended by one overall parity coordinate. The descending layout is
/// the convention of the recorded reference generator in
/// `crates/gf2-coding/tests/data/ebch_128_64_reference.json`.
type Ebch128 = Extended<LayoutView<BinaryPrimeExt, BitVec, BitMatrix>>;

fn ebch_128_64() -> Ebch128 {
    let extension =
        BinaryPrimeExt::new(Gf2mField::new(7, 0b10000011).with_resources(ResourcePolicy::Prepare))
            .expect("x^7 + x + 1 presents GF(2^7)");
    let designed_distance = DesignedDistance::try_from(21).expect("a positive designed distance");
    let base = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance,
    })
    .expect("the pinned BCH(127,64) construction is valid");
    let mother = LayoutView::new(base, SystematicLayout::MessageParityDescending);
    let code = Extended::new(mother).expect("an extended BCH code fits in memory");
    assert_eq!((code.n(), code.k()), (128, 64), "pinned eBCH(128,64) shape");
    code
}

fn run() -> Result<(), String> {
    let Some(args) = parse_args()? else {
        println!("{USAGE}");
        return Ok(());
    };
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let provenance = campaign_provenance(&executable, args.invocation)?;
    let campaign = pinned_campaign(args.seed, args.target_block_errors, provenance)
        .map_err(|error| error.to_string())?;
    let code = ebch_128_64();
    let receipt = osd_ebch::osd_campaign::run_osd_campaign_by_priority(
        &args.checkpoint,
        &campaign,
        args.max_samples,
        args.workers,
        |cell| cell.osd_order,
        || block_evaluator(&code),
    )
    .map_err(|error| error.to_string())?;
    write_receipt(&args.receipt, &receipt)?;
    println!(
        "wrote {} cell attempts to checkpoint {} and receipt {} using {} workers",
        receipt.cell_results.len(),
        args.checkpoint.display(),
        args.receipt.display(),
        args.workers
    );
    Ok(())
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut checkpoint = None;
    let mut receipt = None;
    let mut seed = DEFAULT_SEED;
    let mut max_samples = DEFAULT_MAX_SAMPLES;
    let mut invocation: Vec<String> = std::env::args().collect();
    let arguments: Vec<String> = invocation.iter().skip(1).cloned().collect();
    let mut target_block_errors = DEFAULT_TARGET_BLOCK_ERRORS;
    let mut workers = None;
    let mut index = 0;

    while index < arguments.len() {
        match arguments[index].as_str() {
            "--help" | "-h" => return Ok(None),
            "--checkpoint" => {
                checkpoint = Some(required_value(&arguments, &mut index, "--checkpoint")?);
            }
            "--receipt" => {
                receipt = Some(required_value(&arguments, &mut index, "--receipt")?);
            }
            "--seed" => {
                let value = required_value(&arguments, &mut index, "--seed")?;
                seed = parse_u64(&value, "--seed")?;
            }
            "--max-samples" => {
                let value = required_value(&arguments, &mut index, "--max-samples")?;
                max_samples = value
                    .parse()
                    .map_err(|_| format!("--max-samples must be an integer, got {value:?}"))?;
                if max_samples == 0 {
                    return Err("--max-samples must be positive".to_owned());
                }
            }
            "--target-block-errors" => {
                let value = required_value(&arguments, &mut index, "--target-block-errors")?;
                target_block_errors = value.parse().map_err(|_| {
                    format!("--target-block-errors must be an integer, got {value:?}")
                })?;
                if target_block_errors == 0 {
                    return Err("--target-block-errors must be positive".to_owned());
                }
            }
            "--workers" => {
                let value = required_value(&arguments, &mut index, "--workers")?;
                workers =
                    Some(value.parse::<NonZeroUsize>().map_err(|_| {
                        format!("--workers must be a positive integer, got {value:?}")
                    })?);
            }
            option if option.starts_with('-') => {
                return Err(format!("unknown option {option:?}\n\n{USAGE}"));
            }
            positional => return Err(format!("unexpected positional argument {positional:?}")),
        }
        index += 1;
    }

    // The recorded argument vector reproduces the run, so it always names the
    // resolved worker count even when the flag was left to its default.
    let workers = match workers {
        Some(workers) => workers,
        None => {
            let workers = available_parallelism();
            invocation.push("--workers".to_owned());
            invocation.push(workers.to_string());
            workers
        }
    };

    Ok(Some(Args {
        checkpoint: checkpoint
            .ok_or_else(|| "--checkpoint is required".to_owned())
            .map(PathBuf::from)?,
        receipt: receipt
            .ok_or_else(|| "--receipt is required".to_owned())
            .map(PathBuf::from)?,
        seed,
        max_samples,
        target_block_errors,
        workers,
        invocation,
    }))
}

fn available_parallelism() -> NonZeroUsize {
    std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}

fn required_value(arguments: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    arguments
        .get(*index)
        .cloned()
        .ok_or_else(|| format!("{option} requires a value"))
}

fn parse_u64(value: &str, option: &str) -> Result<u64, String> {
    let (digits, radix) = value
        .strip_prefix("0x")
        .map_or((value, 10), |digits| (digits, 16));
    u64::from_str_radix(digits, radix)
        .map_err(|_| format!("{option} must be an unsigned integer, got {value:?}"))
}

fn pinned_campaign(
    seed: u64,
    target_block_errors: u64,
    provenance: OsdCampaignProvenance,
) -> Result<OsdCampaign, OsdCampaignError> {
    let mut cells = Vec::with_capacity(PINNED_EB_N0_DB.len() * 2);
    for (index, (&eb_n0_db, &precision)) in PINNED_EB_N0_DB
        .iter()
        .zip(ORDER_2_DIGITIZATION_PRECISION.iter())
        .enumerate()
    {
        cells.push(OsdCell::new(
            format!("order-2-point-{index:02}")
                .parse()
                .expect("static cell id"),
            eb_n0_db,
            2,
            precision,
        )?);
    }
    for (index, (&eb_n0_db, &precision)) in PINNED_EB_N0_DB
        .iter()
        .zip(ORDER_1_DIGITIZATION_PRECISION.iter())
        .enumerate()
    {
        cells.push(OsdCell::new(
            format!("order-1-point-{index:02}")
                .parse()
                .expect("static cell id"),
            eb_n0_db,
            1,
            precision,
        )?);
    }
    let interval =
        BinomialIntervalSpec::new(BinomialIntervalMethod::NegativeBinomialClopperPearson, 0.95)?;
    OsdCampaign::new(seed, cells, interval, target_block_errors, provenance)
}

/// One worker's block evaluator. Every block seeks the cell's stream to its own
/// reserved region, so an evaluator carries no state from one block to the next.
struct CellEvaluator<'a> {
    code: &'a Ebch128,
    channel: BpskAwgnChannel,
    binding: Option<CellBinding>,
}

fn block_evaluator(code: &Ebch128) -> impl FnMut(OsdBlockContext<'_>) -> OsdBlockOutcome + '_ {
    let mut evaluator = CellEvaluator::new(code);
    move |context| evaluator.sample(context)
}

struct CellBinding {
    cell_id: OsdCellId,
    decoder: GeneratorMatrixOsdDecoder<Ebch128>,
    stream: OsdBlockStream,
}

impl<'a> CellEvaluator<'a> {
    fn new(code: &'a Ebch128) -> Self {
        Self {
            code,
            channel: BpskAwgnChannel,
            binding: None,
        }
    }

    fn sample(&mut self, context: OsdBlockContext<'_>) -> OsdBlockOutcome {
        let rebind = self
            .binding
            .as_ref()
            .is_none_or(|binding| binding.cell_id != context.cell.id);
        if rebind {
            self.binding = Some(CellBinding {
                cell_id: context.cell.id.clone(),
                decoder: GeneratorMatrixOsdDecoder::new(
                    self.code.clone(),
                    OsdConfig::new(usize::from(context.cell.osd_order)),
                )
                .expect("a BCH code has a generator matrix"),
                stream: OsdBlockStream::new(context.seed),
            });
        }
        let binding = self.binding.as_mut().expect("the cell was just bound");

        binding.stream.seek_to_block(context.block_index);
        let frame = simulate_frame(
            self.code,
            &binding.decoder,
            &self.channel,
            context.cell.eb_n0_db,
            binding.stream.rng_mut(),
        );
        binding
            .stream
            .debug_assert_block_budget(context.block_index);
        OsdBlockOutcome {
            information_bits: self.code.k() as u64,
            information_bit_errors: frame.bit_errors,
            work: frame.work,
        }
    }
}

struct FrameResult {
    bit_errors: u64,
    work: OsdWorkCounters,
}

fn simulate_frame(
    code: &Ebch128,
    decoder: &GeneratorMatrixOsdDecoder<Ebch128>,
    channel: &BpskAwgnChannel,
    eb_n0_db: f64,
    rng: &mut ChaCha20Rng,
) -> FrameResult {
    let mut message = BitVec::zeros(code.k());
    for bit in 0..code.k() {
        message.set(bit, rng.gen());
    }
    let codeword = code
        .encode(&message)
        .expect("a k-bit message encodes under the pinned code");
    let llrs =
        channel.transmit_and_demodulate(&codeword, gf2_coding::EbN0Db(eb_n0_db), code.rate(), rng);
    let result = decoder
        .decode(&llrs)
        .expect("pinned eBCH dimensions must match the OSD decoder");
    let decoder_work = result.work();
    let work = OsdWorkCounters {
        eliminations: decoder_work.eliminations() as u64,
        generated_patterns: decoder_work.generated_patterns() as u64,
        tested_candidates: decoder_work.tested_candidates() as u64,
    };
    let decoded = result
        .into_decoded_bits()
        .expect("an uncapped OSD run tests its order-zero candidate");
    let bit_errors = (0..code.k())
        .filter(|&bit| decoded.get(bit) != message.get(bit))
        .count() as u64;
    FrameResult { bit_errors, work }
}

#[derive(serde::Deserialize)]
struct CampaignBuild {
    sha256: Sha256Digest,
    behavior_sha256: Sha256Digest,
    git_revision: GitRevision,
    deps_source_revision: GitRevision,
    deps_source_dirty: bool,
    compiler_version: String,
    rng_version: String,
    configuration: ArtifactIdentity,
    measurement_behavior: ArtifactIdentity,
}

fn campaign_provenance(
    executable: &Path,
    invocation: Vec<String>,
) -> Result<OsdCampaignProvenance, String> {
    let path = executable.with_added_extension("build.json");
    let bytes = std::fs::read(&path).map_err(|error| {
        format!("cannot read {} ({error}). Build the campaign with experiments/osd-ebch/build_campaign.py", path.display())
    })?;
    let build: CampaignBuild = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid OSD build record {} ({error})", path.display()))?;
    let digest = Sha256Digest::of_file(executable).map_err(|error| error.to_string())?;
    if build.sha256 != digest {
        return Err("OSD executable digest differs from its build record. Rebuild with experiments/osd-ebch/build_campaign.py".to_owned());
    }
    let cpu = CpuIdentity::observe().map_err(|error| error.to_string())?;
    let runtime = Provenance {
        git_revision: build.git_revision,
        binary_sha256: Some(digest),
        deps_source_revision: Some(build.deps_source_revision),
        deps_source_dirty: Some(build.deps_source_dirty),
        compiler_version: build.compiler_version,
        rng_algorithm: RngAlgorithm::ChaCha20,
        rng_version: build.rng_version,
        invocation,
        accelerator_runtime: Availability::NotPresent,
        cpu_model: cpu.model,
        cpu_physical_cores: Some(cpu.physical_cores),
        cpu_logical_threads: Some(cpu.logical_threads),
        gpu_model: Availability::NotPresent,
    };
    Ok(OsdCampaignProvenance {
        runtime,
        behavior_sha256: Some(build.behavior_sha256),
        configuration: build.configuration,
        measurement_behavior: build.measurement_behavior,
    })
}

fn write_receipt(
    path: &Path,
    receipt: &osd_ebch::osd_campaign::OsdCampaignReceipt,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(receipt)
        .map_err(|error| format!("serialize receipt: {error}"))?;
    publish_atomic(path, &bytes)
        .map_err(|error| format!("write receipt {}: {error}", path.display()))
}

#[cfg(test)]
#[path = "../../tests/support/campaign_build.rs"]
mod campaign_build;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_two_target_matches_the_pinned_evidence() {
        let dir = gf2_core::test_scratch::scratch("osd-target-fixture");
        let executable = dir.path().join("producer");
        std::fs::write(&executable, "producer").unwrap();
        campaign_build::attach(&executable);
        let provenance = campaign_provenance(&executable, vec!["test".to_owned()]).unwrap();
        let campaign = pinned_campaign(42, 1_000_000, provenance).unwrap();
        let code = ebch_128_64();
        let receipt = osd_ebch::osd_campaign::run_osd_campaign(
            dir.path().join("checkpoint.json"),
            &campaign,
            64,
            NonZeroUsize::MIN,
            || block_evaluator(&code),
        )
        .unwrap();
        let cell = receipt
            .cell_results
            .iter()
            .find(|r| r.cell.id.as_str() == "order-2-point-00")
            .expect("the pinned target was sampled");
        assert_eq!(cell.seed, 6873647415619822776_u64);
        assert_eq!(cell.samples, 64);
        assert_eq!(cell.sampled_bits, 64 * 64);
        assert_eq!(cell.bit_errors, 112);
        assert_eq!(cell.block_errors, 8);
        assert_eq!(cell.squared_block_bit_errors, Some(1584));
        assert_eq!(cell.work.eliminations, 64);
        assert_eq!(cell.work.generated_patterns, 133_184);
        assert_eq!(cell.work.tested_candidates, 133_184);
    }

    #[test]
    fn build_record_follows_the_executable_and_rejects_replacement() {
        let dir = gf2_core::test_scratch::scratch("osd-build");
        let directory = dir.path().join("original");
        std::fs::create_dir(&directory).unwrap();
        let executable = directory.join("producer");
        std::fs::write(&executable, "producer").unwrap();
        assert!(campaign_provenance(&executable, vec![])
            .unwrap_err()
            .contains("build_campaign.py"));
        campaign_build::attach(&executable);
        let original = campaign_provenance(&executable, vec![]).unwrap();
        let moved = dir.path().join("moved");
        std::fs::rename(directory, &moved).unwrap();
        let executable = moved.join("producer");
        std::fs::write(moved.join("campaign.rs"), "different source").unwrap();
        assert_eq!(campaign_provenance(&executable, vec![]).unwrap(), original);
        std::fs::write(&executable, "other producer").unwrap();
        assert!(campaign_provenance(&executable, vec![])
            .unwrap_err()
            .contains("digest"));
    }
}

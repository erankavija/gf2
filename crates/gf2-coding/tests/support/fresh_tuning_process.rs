//! Guarded fresh-process protocol for the coding tuning section.
//! Installing a profile resolves the process-wide tuning authority once, so
//! every case that needs its own installed value runs in a child process
//! started from the test binary. This mirrors the algebra owner's protocol at
//! `crates/gf2-algebra/tests/support/fresh_tuning_process.rs`.

#[global_allocator]
static ALLOCATOR: thread_allocations::CountingAllocator = thread_allocations::CountingAllocator;

use gf2_coding::traits::block::BatchEncoder;
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::{Command, Stdio};

use gf2_coding::bch::encode::{
    clmul_fold_accumulators, clmul_fold_run_blocks, EncodeFamily, SystematicLayout,
    TABLE_REMAINDER_BLOCK_BITS,
};
use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
use gf2_coding::test_support;
use gf2_coding::tuning::{self, CodingSelectors, CodingTuning, DecodeSelectors, EncodeSelectors};
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::gf2m::Gf2mField;
use gf2_core::tuning::{CompiledProfileProvenance, PreparedEnvelope, ProfileId, SectionResolution};
use gf2_core::BitVec;

#[cfg(feature = "tuning-profile")]
use gf2_coding::ldpc::{
    BatchRoute, DecodedWord, DecoderAlgorithm, DecoderConfig, LdpcBatchDecoder, LdpcCode,
    LdpcDecoder,
};
#[cfg(feature = "tuning-profile")]
use gf2_coding::traits::conformance::{batch_soft_decoder_contract, ConvergenceMix};
#[cfg(feature = "tuning-profile")]
use gf2_coding::tuning::CodingTuningCodec;
#[cfg(feature = "tuning-profile")]
use gf2_core::tuning::{
    AssemblyProvenance, GitRevision, ProfileRegistry, ProfileRegistryBuilder, RepoRelPath,
    Rfc3339Utc, Sha256,
};
#[cfg(feature = "tuning-profile")]
use gf2_kernels_simd::ldpc_lanes::LANES;

const SENTINEL: &str = "GF2_TUNING_FRESH_CASE";
const SENTINEL_VALUE: &str = "child-v1";
const RESULT_PREFIX: &str = "GF2_TUNING_RESULT=";

/// The batch length every case's selectors admit from, and the shorter of the
/// two lengths every case encodes; it is a rung of the workload-selection
/// contract's ladder.
const BATCH: usize = 16;

/// The longer length every case encodes, four whole lane groups and one frame
/// of a bit-sliced family, so a partition of it crosses lane groups at every
/// worker count.
const LANE_GROUP_BATCH: usize = 257;

/// The fold run length [`FreshProcessCase::ClmulFoldOverrides`] installs:
/// a multiple of no accumulator count the fold derives, and above the
/// structural run of [`corpus_row_b3`].
pub const FOLD_RUN_BLOCKS: usize = 9;

/// The fold accumulator count [`FreshProcessCase::ClmulFoldOverrides`]
/// installs, admissible at every width the chunk fold unrolls.
pub const FOLD_ACCUMULATORS: usize = 5;

/// The decode family the decode cases install, as `lane_min_frames`,
/// `lane_max_edges` and `granules_per_task`; every value differs from its
/// conservative one.
pub const INSTALLED_DECODE: (usize, usize, usize) = (4, 1 << 20, 3);

/// Admission threshold relative to an injected cache budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileAdmission {
    Closed,
    AtCap,
    AboveCap,
}
impl TileAdmission {
    fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::AtCap => "at-cap",
            Self::AboveCap => "above-cap",
        }
    }
    fn parse(name: &str) -> Option<Self> {
        match name {
            "closed" => Some(Self::Closed),
            "at-cap" => Some(Self::AtCap),
            "above-cap" => Some(Self::AboveCap),
            _ => None,
        }
    }
}

/// One named scenario of the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshProcessCase {
    /// Chosen-cache admission and bounded staging under a fallback family.
    TileCapacity(EncodeFamily, TileAdmission),
    /// The full shortened DVB-T2 batch contract under one installed family.
    DvbBatch(EncodeFamily, bool),
    /// Mother-code differential cases under one installed family.
    FamilyContract(EncodeFamily, bool),
    /// No installation: the conservative section governs.
    ConservativeDefault,
    /// A programmatically compiled envelope admitting the table family.
    TableRemainderCompiled,
    /// The same selectors, with the buffer shapes watched across repeated
    /// batches rather than the codewords compared.
    TableRemainderAllocation,
    /// The same selectors carried through the owner codec's canonical JSON.
    #[cfg(feature = "tuning-profile")]
    TableRemainderEncoded,
    /// A compiled envelope admitting the bit-sliced interleaved family, with
    /// the buffer shapes watched across repeated batches.
    BitsliceInterleavedAllocation,
    /// Selectors admitting the bit-sliced interleaved family, carried through
    /// the owner codec's canonical JSON.
    #[cfg(feature = "tuning-profile")]
    BitsliceInterleavedEncoded,
    /// A compiled envelope admitting the carry-less-multiply fold family,
    /// with the buffer shapes watched across repeated batches.
    ClmulFoldAllocation(bool),
    /// Selectors admitting the carry-less-multiply fold family, carried
    /// through the owner codec's canonical JSON.
    #[cfg(feature = "tuning-profile")]
    ClmulFoldEncoded,
    /// A compiled envelope admitting the carry-less-multiply fold family with
    /// [`FOLD_ACCUMULATORS`] and [`FOLD_RUN_BLOCKS`] as its overrides, with a
    /// workspace's fold shape reported when built and after a batch.
    ClmulFoldOverrides,
    /// A compiled envelope carrying a decode family beside selectors
    /// admitting the table family.
    DecodeFamilyCompiled,
    /// The same two families carried through the owner codec's canonical
    /// JSON.
    #[cfg(feature = "tuning-profile")]
    DecodeFamilyEncoded,
    /// [`MEASURED_OWNER`] installed, with the batch decoder's routes
    /// reported on either side of its decode selectors.
    #[cfg(feature = "tuning-profile")]
    MeasuredOwnerRoutes,
    /// [`MEASURED_OWNER`] installed, with the batch decoder held to the
    /// shared batch contract on the LDPC batch suite's frames, with the
    /// suite code's QC structure retained and without it.
    #[cfg(feature = "tuning-profile")]
    MeasuredOwnerDecode,
    /// [`MEASURED_OWNER`] installed, with the batch decoder's routes and
    /// results reported on NR BG1 Z=384 at each of [`QC_CALLS`], on the
    /// detected lane backend and held on the portable one.
    #[cfg(feature = "tuning-profile")]
    MeasuredOwnerQc,
}

impl FreshProcessCase {
    fn name(self) -> String {
        if let Self::TileCapacity(family, admission) = self {
            return format!("tile-capacity:{}:{}", family.name(), admission.name());
        }
        if let Self::DvbBatch(family, scalar) = self {
            return format!("dvb-batch:{}:{}", family.name(), scalar);
        }
        if let Self::FamilyContract(family, scalar) = self {
            return format!("family-contract:{}:{}", family.name(), scalar);
        }
        if let Self::ClmulFoldAllocation(scalar) = self {
            return format!("clmul-fold-allocation:{scalar}");
        }
        match self {
            Self::DvbBatch(..)
            | Self::FamilyContract(..)
            | Self::TileCapacity(..)
            | Self::ClmulFoldAllocation(_) => {
                unreachable!()
            }
            Self::ConservativeDefault => "conservative-default",
            Self::TableRemainderCompiled => "table-remainder-compiled",
            Self::TableRemainderAllocation => "table-remainder-allocation",
            #[cfg(feature = "tuning-profile")]
            Self::TableRemainderEncoded => "table-remainder-encoded",
            Self::BitsliceInterleavedAllocation => "bitslice-interleaved-allocation",
            #[cfg(feature = "tuning-profile")]
            Self::BitsliceInterleavedEncoded => "bitslice-interleaved-encoded",
            #[cfg(feature = "tuning-profile")]
            Self::ClmulFoldEncoded => "clmul-fold-encoded",
            Self::ClmulFoldOverrides => "clmul-fold-overrides",
            Self::DecodeFamilyCompiled => "decode-family-compiled",
            #[cfg(feature = "tuning-profile")]
            Self::DecodeFamilyEncoded => "decode-family-encoded",
            #[cfg(feature = "tuning-profile")]
            Self::MeasuredOwnerRoutes => "measured-owner-routes",
            #[cfg(feature = "tuning-profile")]
            Self::MeasuredOwnerDecode => "measured-owner-decode",
            #[cfg(feature = "tuning-profile")]
            Self::MeasuredOwnerQc => "measured-owner-qc",
        }
        .to_owned()
    }

    fn canonical_json(self) -> String {
        format!("{{\"case\":\"{}\"}}", self.name())
    }

    fn parse(value: &serde_json::Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or("fresh-process case is not an object")?;
        if object.len() != 1 {
            return Err("fresh-process case has unexpected fields".to_owned());
        }
        if let Some(name) = object.get("case").and_then(serde_json::Value::as_str) {
            if let Some(rest) = name.strip_prefix("tile-capacity:") {
                let (family, admission) = rest.split_once(':').ok_or("invalid tile case")?;
                return Ok(Self::TileCapacity(
                    EncodeFamily::from_name(family).ok_or("unknown family")?,
                    TileAdmission::parse(admission).ok_or("unknown admission")?,
                ));
            }
            if let Some(rest) = name.strip_prefix("family-contract:") {
                let (family, scalar) = rest.split_once(':').ok_or("invalid family case")?;
                return Ok(Self::FamilyContract(
                    EncodeFamily::from_name(family).ok_or("unknown family")?,
                    scalar.parse().map_err(|_| "invalid scalar flag")?,
                ));
            }
            if let Some(scalar) = name.strip_prefix("clmul-fold-allocation:") {
                return Ok(Self::ClmulFoldAllocation(
                    scalar.parse().map_err(|_| "invalid scalar flag")?,
                ));
            }
            if let Some(rest) = name.strip_prefix("dvb-batch:") {
                let (family, scalar) = rest.split_once(':').ok_or("invalid DVB case")?;
                return Ok(Self::DvbBatch(
                    EncodeFamily::from_name(family).ok_or("unknown family")?,
                    scalar.parse().map_err(|_| "invalid scalar flag")?,
                ));
            }
        }
        match object.get("case").and_then(serde_json::Value::as_str) {
            Some("conservative-default") => Ok(Self::ConservativeDefault),
            Some("table-remainder-compiled") => Ok(Self::TableRemainderCompiled),
            Some("table-remainder-allocation") => Ok(Self::TableRemainderAllocation),
            #[cfg(feature = "tuning-profile")]
            Some("table-remainder-encoded") => Ok(Self::TableRemainderEncoded),
            Some("bitslice-interleaved-allocation") => Ok(Self::BitsliceInterleavedAllocation),
            #[cfg(feature = "tuning-profile")]
            Some("bitslice-interleaved-encoded") => Ok(Self::BitsliceInterleavedEncoded),
            #[cfg(feature = "tuning-profile")]
            Some("clmul-fold-encoded") => Ok(Self::ClmulFoldEncoded),
            Some("clmul-fold-overrides") => Ok(Self::ClmulFoldOverrides),
            Some("decode-family-compiled") => Ok(Self::DecodeFamilyCompiled),
            #[cfg(feature = "tuning-profile")]
            Some("decode-family-encoded") => Ok(Self::DecodeFamilyEncoded),
            #[cfg(feature = "tuning-profile")]
            Some("measured-owner-routes") => Ok(Self::MeasuredOwnerRoutes),
            #[cfg(feature = "tuning-profile")]
            Some("measured-owner-decode") => Ok(Self::MeasuredOwnerDecode),
            #[cfg(feature = "tuning-profile")]
            Some("measured-owner-qc") => Ok(Self::MeasuredOwnerQc),
            _ => Err("fresh-process case has an unknown case name".to_owned()),
        }
    }
}

pub fn fresh_tuning_process(case: FreshProcessCase) -> Result<serde_json::Value, String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("test binary has no path: {error}"))?;
    let mut child = Command::new(&executable)
        .args(["--exact", "fresh_tuning_process_child", "--nocapture"])
        .env(SENTINEL, SENTINEL_VALUE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot spawn {}: {error}", executable.display()))?;
    child
        .stdin
        .take()
        .ok_or("fresh-process child has no stdin")?
        .write_all(case.canonical_json().as_bytes())
        .map_err(|error| format!("cannot write child case: {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot wait for child: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "fresh-process child exited with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| "fresh-process child stdout is not UTF-8".to_owned())?;
    let results: Vec<&str> = stdout
        .lines()
        // With one test thread, libtest's `test ... ` opens the same line.
        .filter_map(|line| line.split_once(RESULT_PREFIX).map(|(_, result)| result))
        .collect();
    if results.len() != 1 {
        return Err(format!(
            "fresh-process child emitted {} structured results, expected one\n{stdout}",
            results.len()
        ));
    }
    serde_json::from_str(results[0])
        .map_err(|error| format!("fresh-process result is not JSON: {error}"))
}

pub fn child_case() -> Result<Option<FreshProcessCase>, String> {
    let sentinel = match std::env::var(SENTINEL) {
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(format!("cannot read fresh-process sentinel: {error}")),
        Ok(value) => value,
    };
    if sentinel != SENTINEL_VALUE {
        return Err(format!("invalid fresh-process sentinel {sentinel:?}"));
    }
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)
        .map_err(|error| format!("cannot read fresh-process stdin: {error}"))?;
    let value: serde_json::Value = serde_json::from_str(&input)
        .map_err(|error| format!("fresh-process case is not JSON: {error}"))?;
    let case = FreshProcessCase::parse(&value)?;
    if input != case.canonical_json() {
        return Err("fresh-process case is not in canonical compact form".to_owned());
    }
    Ok(Some(case))
}

/// The corpus row B3 of the workload-selection contract: the smallest row
/// whose redundancy makes the table family available.
fn corpus_row_b3() -> BinaryBchCode {
    let extension = BinaryPrimeExt::new(Gf2mField::new(8, 0b1_0001_1101))
        .expect("the contract's B3 primitive polynomial");
    BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance: DesignedDistance::try_from(9).expect("a positive designed distance"),
    })
    .expect("a narrow-sense construction over GF(2^8)")
}

/// `encode` beside the conservative decode family.
fn with_conservative_decode(encode: EncodeSelectors) -> CodingSelectors {
    CodingSelectors {
        encode,
        decode: DecodeSelectors::CONSERVATIVE,
    }
}

/// A selector bound no redundancy or batch length reaches.
const CLOSED: usize = usize::MAX;

/// Selectors admitting the table family, with the bit-sliced family closed so the table arm is the one the seam reaches.
fn selectors_admitting_the_table_family() -> CodingSelectors {
    with_conservative_decode(
        EncodeSelectors::try_new(TABLE_REMAINDER_BLOCK_BITS, BATCH, CLOSED, CLOSED)
            .expect("every selector bound is admissible"),
    )
}

/// The table-family selectors beside [`INSTALLED_DECODE`], so one installed
/// section moves both families off their conservative values.
fn selectors_carrying_a_decode_family() -> CodingSelectors {
    let (lane_min_frames, lane_max_edges, granules_per_task) = INSTALLED_DECODE;
    CodingSelectors {
        decode: DecodeSelectors::try_new(lane_min_frames, lane_max_edges, 1, granules_per_task)
            .expect("a positive group count"),
        ..selectors_admitting_the_table_family()
    }
}

/// The decode family as the child reports it and the parent compares it.
pub fn decode_report(decode: &DecodeSelectors) -> serde_json::Value {
    serde_json::json!({
        "lane_min_frames": decode.lane_min_frames(),
        "lane_max_edges": decode.lane_max_edges(),
        "lane_max_workers": decode.lane_max_workers().get(),
        "granules_per_task": decode.granules_per_task().get(),
    })
}

/// Selectors admitting the bit-sliced interleaved family, with the others
/// closed.
fn selectors_admitting_the_bitslice_family() -> CodingSelectors {
    with_conservative_decode(
        EncodeSelectors::try_new(CLOSED, CLOSED, BATCH, CLOSED)
            .expect("every selector bound is admissible"),
    )
}

/// Selectors admitting the carry-less-multiply fold family, with the others
/// closed.
fn selectors_admitting_the_clmul_family() -> CodingSelectors {
    with_conservative_decode(
        EncodeSelectors::try_new(CLOSED, CLOSED, CLOSED, BATCH)
            .expect("every selector bound is admissible"),
    )
}

fn compiled_envelope(selectors: CodingSelectors) -> PreparedEnvelope {
    let id = ProfileId::parse("encode-dispatch-test").unwrap();
    PreparedEnvelope::compiled(
        id.clone(),
        CompiledProfileProvenance {
            artifact_id: id.clone(),
        },
    )
    .insert(CodingTuning::from_selectors(selectors))
    .unwrap()
    .build()
    .unwrap()
}

/// The registry of the coding owner codec alone.
#[cfg(feature = "tuning-profile")]
pub fn coding_registry() -> ProfileRegistry {
    ProfileRegistryBuilder::new()
        .register::<CodingTuning, CodingTuningCodec>()
        .unwrap()
        .build()
        .unwrap()
}

/// The committed production coding owner envelope: the calibrated selectors
/// of the decoder calibration campaign `@/issue/20af7e6e`.
#[cfg(feature = "tuning-profile")]
pub const MEASURED_OWNER: &str =
    include_str!("../../data/tuning-profiles/gf2-c62356d2-20261109t233411z-3067230.json");

/// [`MEASURED_OWNER`] read through the owner codec.
#[cfg(feature = "tuning-profile")]
pub fn measured_owner() -> PreparedEnvelope {
    coding_registry().from_json(MEASURED_OWNER).unwrap()
}

#[cfg(feature = "tuning-profile")]
fn encoded_envelope(selectors: CodingSelectors) -> PreparedEnvelope {
    let typed = compiled_envelope(selectors);
    let registry = coding_registry();
    let assembly = AssemblyProvenance {
        assembled_at: Rfc3339Utc::parse("2026-09-01T00:00:00Z").unwrap(),
        source_revision: GitRevision::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
        source_dirty: false,
        tool: RepoRelPath::parse("crates/gf2-coding/tests/support/fresh_tuning_process.rs")
            .unwrap(),
        tool_sha256: Sha256::parse(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap(),
    };
    let json = registry.to_json(&typed, &assembly).unwrap();
    registry.from_json(&json).unwrap()
}

/// Runs `case` in the child process.
///
/// # Panics
///
/// Panics when the profile install or a case assertion fails.
pub fn execute_child(case: FreshProcessCase) -> serde_json::Value {
    match case {
        FreshProcessCase::TileCapacity(family, admission) => {
            #[cfg(feature = "parallel")]
            {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .build()
                    .unwrap()
                    .install(|| execute_tile_capacity_child(family, admission))
            }
            #[cfg(not(feature = "parallel"))]
            execute_tile_capacity_child(family, admission)
        }
        FreshProcessCase::FamilyContract(family, scalar) => {
            execute_family_contract_child(family, scalar)
        }
        FreshProcessCase::DvbBatch(family, scalar) => execute_dvb_batch_child(family, scalar),
        FreshProcessCase::ConservativeDefault => execute_conservative_child(),
        FreshProcessCase::TableRemainderCompiled => {
            execute_install_child(compiled_envelope(selectors_admitting_the_table_family()))
        }
        FreshProcessCase::TableRemainderAllocation => execute_allocation_child(
            selectors_admitting_the_table_family(),
            EncodeFamily::TableRemainder,
        ),
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::TableRemainderEncoded => {
            execute_install_child(encoded_envelope(selectors_admitting_the_table_family()))
        }
        FreshProcessCase::BitsliceInterleavedAllocation => execute_allocation_child(
            selectors_admitting_the_bitslice_family(),
            EncodeFamily::BitsliceInterleaved,
        ),
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::BitsliceInterleavedEncoded => {
            execute_install_child(encoded_envelope(selectors_admitting_the_bitslice_family()))
        }
        FreshProcessCase::ClmulFoldAllocation(scalar) => {
            let previous = test_support::force_scalar_encode_kernels(scalar);
            let mut selectors = family_selectors(EncodeFamily::ClmulFold);
            let group_override = scalar.then(|| NonZeroUsize::new(17).unwrap());
            if let Some(group) = group_override {
                assert_eq!(test_support::selected_encode_kernel(), "scalar");
                selectors.encode = selectors.encode.with_clmul_fold_frames(group);
            }
            let result = execute_allocation_child(selectors, EncodeFamily::ClmulFold);
            check_frame_fold_allocations(group_override);
            test_support::force_scalar_encode_kernels(previous);
            result
        }
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::ClmulFoldEncoded => {
            execute_install_child(encoded_envelope(selectors_admitting_the_clmul_family()))
        }
        FreshProcessCase::ClmulFoldOverrides => execute_fold_overrides_child(),
        FreshProcessCase::DecodeFamilyCompiled => {
            execute_install_child(compiled_envelope(selectors_carrying_a_decode_family()))
        }
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::DecodeFamilyEncoded => {
            execute_install_child(encoded_envelope(selectors_carrying_a_decode_family()))
        }
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::MeasuredOwnerRoutes => execute_measured_routes_child(),
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::MeasuredOwnerDecode => execute_measured_decode_child(),
        #[cfg(feature = "tuning-profile")]
        FreshProcessCase::MeasuredOwnerQc => execute_measured_qc_child(),
    }
}

/// The worker counts every case encodes at, spanning the contract's
/// $W \in \{1, 6\}$ and the boundaries either side of it.
const WORKERS: &[usize] = &[1, 2, 6, 7];

/// Encodes the row through every batch entry point and compares the result
/// with the reference family's bytes.
///
/// Returns the selected family and whether every route agreed. The parallel
/// routes are what witness that a worker count changes neither the selected
/// family nor the bytes it writes.
fn encode_and_compare(code: &BinaryBchCode) -> (EncodeFamily, bool) {
    let layout = SystematicLayout::default();
    let selected = gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
        .selected_encode_family(BATCH);
    let mut agrees = selected
        == gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
            .selected_encode_family(LANE_GROUP_BATCH);
    for length in [BATCH, LANE_GROUP_BATCH] {
        agrees &= encode_and_compare_at(code, length);
    }
    (selected, agrees)
}

/// One batch length of [`encode_and_compare`], through every batch entry
/// point and every declared worker count.
fn encode_and_compare_at(code: &BinaryBchCode, length: usize) -> bool {
    let layout = SystematicLayout::default();
    let messages: Vec<BitVec> = (0..length)
        .map(|index| BitVec::random_seeded(code.k(), index as u64 + 1))
        .collect();

    let reference = reference_codewords(code, layout, &messages);

    let mut agrees = gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
        .encode_batch(&messages)
        .expect("a validated batch encodes")
        == reference;
    for &workers in WORKERS {
        let workers = NonZeroUsize::new(workers).expect("a positive worker count");
        agrees &= gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
            .encode_batch_parallel(&messages, workers)
            .expect("a validated batch encodes")
            == reference;
    }
    agrees
}

fn execute_conservative_child() -> serde_json::Value {
    let code = corpus_row_b3();
    assert!(
        gf2_coding::bch::encode::LayoutView::new(code.clone(), SystematicLayout::default())
            .encode_family_available(EncodeFamily::TableRemainder)
    );
    let (selected, agrees) = encode_and_compare(&code);
    let active = tuning::active();
    assert_eq!(active.section, &CodingTuning::CONSERVATIVE);
    assert!(matches!(
        active.resolution,
        SectionResolution::FrozenBeforeInstall { .. }
    ));
    serde_json::json!({
        "family": selected.name(),
        "agrees_with_reference": agrees,
        "decode": decode_report(active.section.decode()),
        "resolution": "frozen-before-install",
    })
}

/// Installs selectors admitting the fold family with [`FOLD_ACCUMULATORS`]
/// and [`FOLD_RUN_BLOCKS`], then reports the fold shape a workspace holds when
/// built and after a batch under them.
///
/// Installation comes first because constructing the code's splitting field
/// resolves the process. Workspace construction prepares the installed shape
/// before the first caller-buffer encode.
fn execute_fold_overrides_child() -> serde_json::Value {
    let mut selectors = selectors_admitting_the_clmul_family();
    selectors.encode = selectors
        .encode
        .with_clmul_fold_accumulators(FOLD_ACCUMULATORS)
        .with_clmul_fold_run_blocks(NonZeroUsize::new(FOLD_RUN_BLOCKS).unwrap());
    gf2_core::tuning::install(compiled_envelope(selectors)).unwrap();

    let code = corpus_row_b3();
    let layout = SystematicLayout::default();
    let mut workspace = code
        .encode_workspace()
        .expect("encode workspace preparation");
    let built =
        test_support::encode_fold_run(&workspace).expect("a workspace prepares the fold family");
    let messages: Vec<BitVec> = (0..BATCH)
        .map(|index| BitVec::random_seeded(code.k(), index as u64 + 1))
        .collect();
    let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
    let (result, allocations) = thread_allocations::count(|| {
        code.encode_batch_into(&messages, &mut workspace, &mut codewords)
    });
    result.expect("a validated batch encodes");
    assert!(allocations.is_zero(), "{allocations:?}");
    let encoded = test_support::encode_fold_run(&workspace)
        .expect("a workspace keeps the fold family prepared");
    let reference = reference_codewords(&code, layout, &messages);
    let (selected, mut agrees) = encode_and_compare(&code);
    {
        use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, FrameSize};
        use gf2_coding::traits::block::{BlockCode, BlockEncoder};
        let shortened = dvb_t2_bch_code(FrameSize::Short, gf2_coding::CodeRate::Rate1_2).unwrap();
        let mut workspace = shortened.encode_workspace().unwrap();
        for len in [1, BATCH, 65] {
            let messages: Vec<_> = (0..len)
                .map(|i| BitVec::random_seeded(shortened.k(), i as u64))
                .collect();
            let reference: Vec<_> = messages
                .iter()
                .map(|m| shortened.encode(m).unwrap())
                .collect();
            let mut output = vec![BitVec::zeros(shortened.n()); len];
            let (result, allocations) = thread_allocations::count(|| {
                shortened.encode_batch_into(&messages, &mut workspace, &mut output)
            });
            result.unwrap();
            assert!(
                allocations.is_zero(),
                "installed overrides are prepared: {allocations:?}"
            );
            agrees &= output == reference;
        }
    }
    serde_json::json!({
        "family": selected.name(),
        "agrees_with_reference": agrees && codewords == reference,
        "built": [built.0, built.1],
        "structural_accumulators": clmul_fold_accumulators(code.n() - code.k(), code.k()),
        "structural_run_blocks": clmul_fold_run_blocks(code.k()).get(),
        "overridden": [encoded.0, encoded.1],
        "resolution": "installed",
    })
}

fn execute_install_child(prepared: PreparedEnvelope) -> serde_json::Value {
    gf2_core::tuning::install(prepared).unwrap();
    let active = tuning::active();
    assert!(matches!(
        active.resolution,
        SectionResolution::Installed { .. }
    ));
    let code = corpus_row_b3();
    let (selected, agrees) = encode_and_compare(&code);
    serde_json::json!({
        "family": selected.name(),
        "agrees_with_reference": agrees,
        "decode": decode_report(active.section.decode()),
        "resolution": "installed",
    })
}

/// Watches the buffers each batch path owns while the installed profile has
/// `expected` selected.
///
/// The workspace claim is the strict one: its shape is read before any
/// encode, so an equal shape after the first batch witnesses that the family
/// preparation happened when the workspace was built, not when the batch
/// selected it. The thread scratch is the entry point that allocates its own
/// result, so its claim is steady state: it sizes on the first batch in this
/// family and reuses that sizing afterwards.
fn execute_allocation_child(
    selectors: CodingSelectors,
    expected: EncodeFamily,
) -> serde_json::Value {
    gf2_core::tuning::install(compiled_envelope(selectors)).unwrap();
    let code = corpus_row_b3();
    let layout = SystematicLayout::default();
    assert_eq!(
        gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
            .selected_encode_family(BATCH),
        expected,
        "this case is only evidence while {expected} is the selected family"
    );

    let messages: Vec<BitVec> = (0..BATCH)
        .map(|index| BitVec::random_seeded(code.k(), index as u64 + 1))
        .collect();
    let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];

    let mut workspace = code
        .encode_workspace()
        .expect("encode workspace preparation");
    let built = test_support::encode_workspace_shape(&workspace);
    let prepared = match expected {
        EncodeFamily::BitsliceInterleaved => !workspace.registers().lanes.is_empty(),
        EncodeFamily::ClmulFold => !workspace.registers().fold.is_empty(),
        _ => !workspace.registers().tables.is_empty(),
    };
    let mut workspace_stable = prepared;
    let mut allocation_free = true;
    for _ in 0..8 {
        let (result, allocations) = thread_allocations::count(|| {
            code.encode_batch_into(&messages, &mut workspace, &mut codewords)
        });
        result.expect("a validated batch encodes");
        allocation_free &= allocations.is_zero();
        workspace_stable &= test_support::encode_workspace_shape(&workspace) == built;
    }

    gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
        .encode_batch(&messages)
        .expect("a validated batch encodes");
    let sized = test_support::encode_scratch_shape::<u64>()
        .expect("the first packed batch sizes this thread's scratch");
    let mut scratch_stable = true;
    for _ in 0..8 {
        gf2_coding::bch::encode::LayoutView::new(code.clone(), layout)
            .encode_batch(&messages)
            .expect("a validated batch encodes");
        scratch_stable &= test_support::encode_scratch_shape::<u64>().as_ref() == Some(&sized);
    }

    serde_json::json!({
        "family": gf2_coding::bch::encode::LayoutView::new(code.clone(), layout).selected_encode_family(BATCH).name(),
        "workspace_shape_stable_from_creation": workspace_stable,
        "allocation_free": allocation_free,
        "scratch_shape_stable_after_first_batch": scratch_stable,
        "resolution": "installed",
    })
}

/// A batch route as the child reports it and the parent compares it.
#[cfg(feature = "tuning-profile")]
pub fn route_report(route: BatchRoute) -> serde_json::Value {
    format!("{route:?}").into()
}

/// Installs [`MEASURED_OWNER`] and returns its decode family.
#[cfg(feature = "tuning-profile")]
fn install_measured_owner() -> &'static DecodeSelectors {
    gf2_core::tuning::install(measured_owner()).unwrap();
    let active = tuning::active();
    assert!(matches!(
        active.resolution,
        SectionResolution::Installed { .. }
    ));
    active.section.decode()
}

/// A code of exactly `edges` Tanner-graph edges, each variable of degree one
/// over eight checks; only its edge count matters to a route.
#[cfg(feature = "tuning-profile")]
fn code_with_edges(edges: usize) -> LdpcCode {
    const CHECKS: usize = 8;
    let coordinates: Vec<(usize, usize)> = (0..edges).map(|v| (v % CHECKS, v)).collect();
    LdpcCode::from_edges(CHECKS, edges, &coordinates)
}

/// Reports, for codes at the decode family's edge bound and one edge past
/// it, the route of every wave size up to two waves, on the detected lane
/// backend and held on the portable one.
#[cfg(feature = "tuning-profile")]
fn execute_measured_routes_child() -> serde_json::Value {
    let decode = install_measured_owner();
    let bound = decode.lane_max_edges();
    let mut routes = Vec::new();
    for edges in [bound, bound + 1] {
        let decoder = LdpcBatchDecoder::new(
            code_with_edges(edges),
            DecoderConfig::default(),
            test_support::LDPC_BATCH_CAP,
            DecodedWord::Codeword,
        );
        let detected: Vec<BatchRoute> = (0..=2 * LANES)
            .map(|frames| decoder.batch_route(frames))
            .collect();
        let portable = decoder.with_portable_lanes();
        for (frames, detected) in detected.into_iter().enumerate() {
            routes.push(serde_json::json!({
                "edges": edges,
                "frames": frames,
                "detected": route_report(detected),
                "portable": route_report(portable.batch_route(frames)),
            }));
        }
    }
    serde_json::json!({
        "decode": decode_report(decode),
        "routes": routes,
        "resolution": "installed",
    })
}

/// The LDPC batch suite's code without its retained QC structure.
#[cfg(feature = "tuning-profile")]
pub fn unstructured_batch_code() -> LdpcCode {
    test_support::ldpc_batch_code().without_quasi_cyclic()
}

/// Holds the installed decoder of every min-sum rule to the shared batch
/// contract against the single-frame decoder, on the suite's code with its
/// QC structure and without it, and reports the route of each wave size of
/// both.
#[cfg(feature = "tuning-profile")]
fn execute_measured_decode_child() -> serde_json::Value {
    let decode = install_measured_owner();
    let frames = test_support::ldpc_batch_frames();
    let cap = test_support::LDPC_BATCH_CAP;
    let mut wave_routes = serde_json::Map::new();
    for (name, code) in [
        ("structured", test_support::ldpc_batch_code()),
        ("unstructured", unstructured_batch_code()),
    ] {
        for algorithm in [
            DecoderAlgorithm::MinSum,
            DecoderAlgorithm::NormalizedMinSum(0.75),
            DecoderAlgorithm::OffsetMinSum(0.5),
        ] {
            let config = DecoderConfig::new(algorithm, true);
            let mut decoder =
                LdpcBatchDecoder::new(code.clone(), config, cap, DecodedWord::Codeword);
            let mut single = LdpcDecoder::with_config(code.clone(), config);
            batch_soft_decoder_contract(
                &mut decoder,
                |llrs| single.decode_to_codeword(llrs, cap),
                &frames,
                ConvergenceMix::EarlyLateAndNonConverging,
            );
        }
        let decoder =
            LdpcBatchDecoder::new(code, DecoderConfig::default(), cap, DecodedWord::Codeword);
        let routes: Vec<serde_json::Value> = (0..=LANES)
            .map(|frames| route_report(decoder.batch_route(frames)))
            .collect();
        wave_routes.insert(name.to_owned(), routes.into());
    }
    serde_json::json!({
        "decode": decode_report(decode),
        "wave_routes": wave_routes,
        "resolution": "installed",
    })
}

/// The `(workers, frames)` calls [`FreshProcessCase::MeasuredOwnerQc`]
/// reports: a wave of one, two and eight frames, a longer batch, and worker
/// counts on either side of the lane route's worker bound.
#[cfg(feature = "tuning-profile")]
pub const QC_CALLS: &[(usize, usize)] = &[
    (1, 1),
    (1, 2),
    (1, 8),
    (1, 9),
    (6, 8),
    (12, 1),
    (12, 8),
    (24, 8),
];

/// Reports the route of each of [`QC_CALLS`] on NR BG1 Z=384 with its
/// structure attached and without it, and decodes the attached code's calls
/// against the single-frame decoder on both lane backends.
#[cfg(feature = "tuning-profile")]
fn execute_measured_qc_child() -> serde_json::Value {
    use gf2_coding::ldpc::QuasiCyclicLdpc;
    use gf2_coding::llr::Llr;
    use gf2_coding::traits::{BatchSoftDecoder, DecodeOutcome};

    let decode = install_measured_owner();
    let structure = QuasiCyclicLdpc::nr_5g(1, 384);
    let attached = LdpcCode::from_quasi_cyclic(&structure);
    let unattached = LdpcCode::from_edges(
        structure.expanded_rows(),
        structure.expanded_cols(),
        &structure.to_edges(),
    );
    let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true);
    let cap = 2;
    let mut single = LdpcDecoder::with_config(attached.clone(), config);
    let mut reports = Vec::new();
    for (structured, code) in [(true, &attached), (false, &unattached)] {
        for portable in [false, true] {
            let mut decoder =
                LdpcBatchDecoder::new(code.clone(), config, cap, DecodedWord::Codeword);
            if portable {
                decoder = decoder.with_portable_lanes();
            }
            for &(workers, frames) in QC_CALLS {
                let workers = NonZeroUsize::new(workers).unwrap();
                let route = decoder.batch_route_with_workers(frames, workers);
                let mut executed = serde_json::Value::Null;
                if structured {
                    let llrs: Vec<Vec<Llr>> = (0..frames)
                        .map(|frame| {
                            (0..code.n())
                                .map(|i| {
                                    Llr::new(if (i + frame).is_multiple_of(31) {
                                        -1.0
                                    } else {
                                        2.0
                                    })
                                })
                                .collect()
                        })
                        .collect();
                    let views: Vec<&[Llr]> = llrs.iter().map(Vec::as_slice).collect();
                    let mut decoded = vec![BitVec::new(); frames];
                    let mut outcomes = vec![DecodeOutcome::default(); frames];
                    decoder.decode_batch_with_workers(&views, &mut decoded, &mut outcomes, workers);
                    for (frame, view) in views.iter().enumerate() {
                        let expected = single.decode_to_codeword(view, cap);
                        assert_eq!(decoded[frame], expected.decoded_bits, "frame {frame}");
                        assert_eq!(outcomes[frame], expected.outcome(), "frame {frame}");
                    }
                    executed = route_report(
                        decoder
                            .last_wave_route()
                            .expect("a decoded call has a last wave"),
                    );
                }
                reports.push(serde_json::json!({
                    "structured": structured,
                    "portable": portable,
                    "workers": workers.get(),
                    "frames": frames,
                    "route": route_report(route),
                    "executed": executed,
                }));
            }
        }
    }
    serde_json::json!({
        "decode": decode_report(decode),
        "routes": reports,
        "resolution": "installed",
    })
}

pub fn emit_result(value: serde_json::Value) {
    println!(
        "{RESULT_PREFIX}{}",
        serde_json::to_string(&value).expect("structured result is serializable")
    );
}

fn execute_dvb_batch_child(family: EncodeFamily, scalar: bool) -> serde_json::Value {
    use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, FrameSize};
    use gf2_coding::traits::block::{BatchEncoder, BlockCode, BlockEncoder};
    use gf2_coding::CodeRate;
    gf2_core::tuning::install(compiled_envelope(family_selectors(family))).unwrap();
    let previous = test_support::force_scalar_encode_kernels(scalar);
    for frame in [FrameSize::Short, FrameSize::Normal] {
        for rate in [
            CodeRate::Rate1_2,
            CodeRate::Rate3_5,
            CodeRate::Rate2_3,
            CodeRate::Rate3_4,
            CodeRate::Rate4_5,
            CodeRate::Rate5_6,
        ] {
            let code = dvb_t2_bch_code(frame, rate).unwrap();
            let mut workspace = code.encode_workspace().unwrap();
            assert_eq!(code.mother().selected_encode_family(65), family);
            for len in [0, 1, 63, 64, 65] {
                let messages: Vec<_> = (0..len)
                    .map(|i| match i % 8 {
                        0 => BitVec::zeros(code.k()),
                        1 => BitVec::ones(code.k()),
                        2 => BitVec::random_seeded(code.k(), i as u64),
                        other => {
                            let mut m = BitVec::zeros(code.k());
                            let bit = [0, 1, 63, 64, code.k() - 1][other - 3];
                            m.set(bit, true);
                            m
                        }
                    })
                    .collect();
                let expected: Vec<_> = messages.iter().map(|m| code.encode(m).unwrap()).collect();
                let mut outputs = vec![BitVec::zeros(code.n()); len];
                for _ in 0..2 {
                    let (result, allocations) = thread_allocations::count(|| {
                        code.encode_batch_into(&messages, &mut workspace, &mut outputs)
                    });
                    result.unwrap();
                    assert!(
                        allocations.is_zero(),
                        "{family}, {frame:?}, {rate:?}, {len}: {allocations:?}"
                    );
                    assert_eq!(outputs, expected);
                    for output in &outputs {
                        if output.len() % 64 != 0 {
                            assert_eq!(output.words().last().unwrap() >> (output.len() % 64), 0);
                        }
                    }
                }
                assert_eq!(code.encode_batch(&messages).unwrap(), expected);
                let capacity = NonZeroUsize::new(3).unwrap();
                let mut tile = code.encode_workspace_with_batch_capacity(capacity).unwrap();
                code.encode_batch_into(&messages, &mut tile, &mut outputs)
                    .unwrap();
                assert_eq!(outputs, expected);
            }
        }
    }
    test_support::force_scalar_encode_kernels(previous);
    serde_json::json!({"family": family.name(), "matrix": true})
}

fn family_selectors(family: EncodeFamily) -> CodingSelectors {
    let encode = match family {
        EncodeFamily::REFERENCE => EncodeSelectors::try_new(CLOSED, CLOSED, CLOSED, CLOSED),
        EncodeFamily::TableRemainder => EncodeSelectors::try_new(0, 0, CLOSED, CLOSED),
        EncodeFamily::BitsliceInterleaved => EncodeSelectors::try_new(CLOSED, CLOSED, 0, CLOSED),
        EncodeFamily::ClmulFold => EncodeSelectors::try_new(CLOSED, CLOSED, CLOSED, 0),
        _ => unreachable!("registered family"),
    }
    .unwrap();
    with_conservative_decode(encode)
}

fn reference_codewords(
    code: &BinaryBchCode,
    layout: SystematicLayout,
    messages: &[BitVec],
) -> Vec<BitVec> {
    use gf2_coding::bch::encode::SystematicKernel;
    use gf2_core::gfp::Fp;
    let plan = code.systematic_plan(layout);
    let mut registers = <BitVec as SystematicKernel<Fp<2>>>::registers(&plan);
    messages
        .iter()
        .map(|message| {
            let mut output = BitVec::zeros(code.n());
            <BitVec as SystematicKernel<Fp<2>>>::encode_systematic_with(
                &plan,
                message,
                &mut registers,
                &mut output,
            )
            .unwrap();
            output
        })
        .collect()
}

// W1 B1 and B2, both shorter than one chunk-fold accumulator group.
const SHORT_FOLD_ROWS: [(usize, u64, u64); 2] = [(4, 0b10011, 7), (7, 0b10000011, 21)];

fn binary_narrow_sense((degree, modulus, distance): (usize, u64, u64)) -> BinaryBchCode {
    BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension: BinaryPrimeExt::new(Gf2mField::new(degree, modulus)).unwrap(),
        designed_distance: DesignedDistance::try_from(distance).unwrap(),
    })
    .unwrap()
}

fn check_frame_fold_allocations(group_override: Option<NonZeroUsize>) {
    use gf2_coding::bch::encode::LayoutView;

    for code in SHORT_FOLD_ROWS.map(binary_narrow_sense) {
        assert_eq!(clmul_fold_accumulators(code.n() - code.k(), code.k()), 0);
        for layout in [
            SystematicLayout::MessageParityAscending,
            SystematicLayout::MessageParityDescending,
        ] {
            let view = LayoutView::new(code.clone(), layout);
            let group = view.encode_batch_granularity().get();
            if let Some(overridden) = group_override {
                assert_eq!(group, overridden.get());
            }
            for batch in [1, group - 1, group, group + 1] {
                assert_eq!(view.selected_encode_family(batch), EncodeFamily::ClmulFold);
                let messages: Vec<_> = (0..batch)
                    .map(|i| BitVec::random_seeded(code.k(), i as u64 + 1))
                    .collect();
                let mut output = vec![BitVec::ones(code.n()); batch];
                let mut workspace = view.encode_workspace().unwrap();
                let shape = test_support::encode_workspace_shape(&workspace);
                for _ in 0..2 {
                    let (result, requests) = thread_allocations::count(|| {
                        view.encode_batch_into(&messages, &mut workspace, &mut output)
                    });
                    result.unwrap();
                    assert!(
                        requests.is_zero(),
                        "n={}, batch={batch}: {requests:?}",
                        code.n()
                    );
                    assert_eq!(test_support::encode_workspace_shape(&workspace), shape);
                }
            }
        }
    }
}

fn execute_family_contract_child(family: EncodeFamily, scalar: bool) -> serde_json::Value {
    use gf2_coding::bch::encode::LayoutView;
    use gf2_coding::traits::block::BlockEncoder;
    gf2_core::tuning::install(compiled_envelope(family_selectors(family))).unwrap();
    let previous = test_support::force_scalar_encode_kernels(scalar);
    let shapes = SHORT_FOLD_ROWS.into_iter().chain([
        (3, 0b1011, 3),
        (4, 0b10011, 5),
        (14, 0b100000000101011, 25),
        (16, 0b10000000000101101, 25),
        (4, 0b10011, 1),
        (4, 0b10011, 3),
        (4, 0b10011, 15),
        (4, 0b10011, 16),
        (8, 0b100011101, 9),
        (8, 0b100011101, 17),
        (13, 0b10000000011011, 11),
        (10, 0b10000001001, 57),
        (6, 0b1000011, 17),
        (6, 0b1000011, 11),
        (7, 0b10000011, 65),
        (8, 0b100011101, 61),
        (9, 0b1000010001, 87),
    ]);
    let mut codes: Vec<_> = shapes.map(binary_narrow_sense).collect();
    for (degree, modulus, distance) in [(4, 0b10011, 2), (7, 0b10000011, 22), (8, 0b100011101, 18)]
    {
        codes.push(
            BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: BinaryPrimeExt::new(Gf2mField::new(degree, modulus)).unwrap(),
                first_root: gf2_coding::bch::spec::RootExponent::from(0),
                designed_distance: DesignedDistance::try_from(distance).unwrap(),
            })
            .unwrap(),
        );
    }
    for code in codes {
        for layout in [
            SystematicLayout::MessageParityAscending,
            SystematicLayout::MessageParityDescending,
        ] {
            let view = LayoutView::new(code.clone(), layout);
            let selected = if view.encode_family_available(family) {
                family
            } else {
                EncodeFamily::REFERENCE
            };
            assert_eq!(view.selected_encode_family(65), selected);
            let wide = code.n() > 8191;
            let mut lengths = if wide {
                vec![0, 1, 16, 63, 64, 65]
            } else {
                vec![0, 1, 63, 64, 65, 129, 257]
            };
            if code.n() <= 255 {
                lengths.extend([16, 256, 4096]);
            }
            if selected == EncodeFamily::ClmulFold
                && clmul_fold_accumulators(code.n() - code.k(), code.k()) == 0
            {
                let group = view.encode_batch_granularity().get();
                assert_eq!(
                    group,
                    gf2_coding::bch::encode::clmul_fold_frames(code.n() - code.k(), code.k()).get()
                );
                lengths.extend([group - 1, group, group + 1]);
                lengths.sort_unstable();
                lengths.dedup();
            }
            for len in lengths {
                let messages: Vec<_> = (0..len)
                    .map(|i| {
                        let mut message = BitVec::random_seeded(code.k(), i as u64 + 7);
                        if i % 3 == 0 {
                            message = BitVec::zeros(code.k());
                        }
                        if i % 3 == 1 {
                            message = BitVec::ones(code.k());
                        }
                        message
                    })
                    .collect();
                let reference = reference_codewords(&code, layout, &messages);
                assert_eq!(view.encode_batch(&messages).unwrap(), reference);
                let mut workspace = view.encode_workspace().unwrap();
                let mut outputs = vec![BitVec::ones(code.n()); len];
                view.encode_batch_into(&messages, &mut workspace, &mut outputs)
                    .unwrap();
                assert_eq!(outputs, reference);
                for output in &outputs {
                    if output.len() % 64 != 0 {
                        assert_eq!(output.words().last().unwrap() >> (output.len() % 64), 0);
                    }
                }

                for &workers in if wide { &[1, 3][..] } else { &[1, 3, 66][..] } {
                    assert_eq!(
                        view.encode_batch_parallel(&messages, NonZeroUsize::new(workers).unwrap())
                            .unwrap(),
                        reference
                    );
                }
            }
            for bit in [0, 1, 63, 64, code.k().saturating_sub(1)] {
                if bit >= code.k() {
                    continue;
                }
                for user in [bit, code.k() - 1 - bit] {
                    let mut message = BitVec::zeros(code.k());
                    message.set(user, true);
                    assert_eq!(
                        view.encode_batch(&[message.clone()]).unwrap(),
                        reference_codewords(&code, layout, &[message])
                    );
                }
            }
            for zeros in [0usize, 1, 31, 32, 33, 63, 64, 65, code.k()] {
                let mut message = BitVec::random_seeded(code.k(), zeros as u64 + 1);
                for bit in 0..zeros.min(code.k()) {
                    message.set(bit, false);
                    message.set(code.k() - 1 - bit, false);
                }
                assert_eq!(
                    view.encode_batch(&[message.clone()]).unwrap(),
                    reference_codewords(&code, layout, &[message])
                );
            }
            if !wide {
                gf2_coding::traits::block::conformance::batch_encoder_contract(
                    &view,
                    |i| BitVec::random_seeded(code.k(), i as u64),
                    |m| view.encode(m).unwrap(),
                    BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
                        extension: BinaryPrimeExt::new(Gf2mField::new(2, 0b111)).unwrap(),
                        designed_distance: DesignedDistance::try_from(3).unwrap(),
                    })
                    .unwrap()
                    .encode_workspace()
                    .unwrap(),
                    None,
                );
            }
        }
    }
    test_support::force_scalar_encode_kernels(previous);
    serde_json::json!({"contract":true})
}

fn execute_tile_capacity_child(
    family: EncodeFamily,
    admission: TileAdmission,
) -> serde_json::Value {
    use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbBchParams, FrameSize};
    use gf2_coding::traits::block::{BlockCode, BlockEncoder};
    use gf2_coding::CodeRate;
    use gf2_kernels_simd::bch_encode::BITSLICE_LANES;
    let params = DvbBchParams::for_code(FrameSize::Short, CodeRate::Rate1_2);
    let mother_n = (1usize << params.field_m) - 1;
    let mother_k = mother_n - params.m;
    let bytes = 8 * (mother_k.div_ceil(64) + mother_n.div_ceil(64));
    let group = NonZeroUsize::new(BITSLICE_LANES).unwrap();
    // The injected budget admits a second, partial group on every host. The
    // query below shares production's pure tile calculation, and its result
    // sizes real staging through the caller's capacity override.
    let cap = group.get() + 7;
    let cache_bytes = 2 * bytes * cap;
    assert!(cap > group.get(), "at-cap coverage must exceed one group");
    let threshold = match admission {
        TileAdmission::Closed => usize::MAX,
        TileAdmission::AtCap => cap,
        TileAdmission::AboveCap => cap + 1,
    };
    let tile = test_support::bch_encode_tile_capacity(cache_bytes, bytes, group, true, threshold);
    assert_eq!(
        tile.get(),
        if admission == TileAdmission::AtCap {
            cap
        } else {
            group.get()
        }
    );
    let encode = match family {
        EncodeFamily::TableRemainder => EncodeSelectors::try_new(0, 0, threshold, CLOSED),
        EncodeFamily::ClmulFold => EncodeSelectors::try_new(CLOSED, CLOSED, threshold, 0),
        _ => unreachable!("fallback families"),
    }
    .unwrap();
    gf2_core::tuning::install(compiled_envelope(with_conservative_decode(encode))).unwrap();
    let code = dvb_t2_bch_code(FrameSize::Short, CodeRate::Rate1_2).unwrap();
    let mut default = code.encode_workspace().unwrap();
    let mut workers = code
        .encode_workspaces(NonZeroUsize::new(3).unwrap())
        .unwrap();
    let host_tile = test_support::bch_encode_tile_capacity(
        gf2_core::compute::HostCaches::detect().l2,
        bytes,
        group,
        true,
        threshold,
    );
    assert_eq!(code.encode_batch_granularity(), host_tile);
    assert_eq!(default.batch_capacity(), Some(host_tile));
    for worker in &workers {
        assert_eq!(worker.batch_capacity(), Some(host_tile));
    }
    let mut chosen = code.encode_workspace_with_batch_capacity(tile).unwrap();
    assert_eq!(chosen.batch_capacity(), Some(tile));
    let messages: Vec<_> = (0..tile.get() + 1)
        .map(|i| gf2_core::BitVec::random_seeded(code.k(), i as u64))
        .collect();
    let expected: Vec<_> = messages.iter().map(|m| code.encode(m).unwrap()).collect();
    let mut outputs = vec![gf2_core::BitVec::zeros(code.n()); messages.len()];
    // Stay below admission to witness the table/fold fallback too.
    assert_eq!(code.mother().selected_encode_family(1), family);
    if admission != TileAdmission::AtCap {
        assert_eq!(code.mother().selected_encode_family(tile.get()), family);
    }
    for scratch in [&mut default, &mut chosen] {
        for len in [1, tile.get(), tile.get() + 1] {
            let (result, allocations) = thread_allocations::count(|| {
                code.encode_batch_into(&messages[..len], scratch, &mut outputs[..len])
            });
            result.unwrap();
            assert!(allocations.is_zero(), "{allocations:?}");
            assert_eq!(outputs[..len], expected[..len]);
        }
    }
    code.encode_batch_parallel_into(&messages, &mut workers, &mut outputs)
        .unwrap();
    assert_eq!(outputs, expected);
    if admission == TileAdmission::AtCap {
        assert_eq!(tile.get(), cap);
        assert!(tile.get() > group.get());
        // Full tiles use the same active-family selection as an equally sized
        // whole mother batch; the short final tile is checked above too.
        let mother_messages = vec![gf2_core::BitVec::zeros(mother_k); tile.get()];
        let whole = code.mother().encode_batch(&mother_messages).unwrap();
        let mut workspace = code.mother().encode_workspace().unwrap();
        let mut into = vec![gf2_core::BitVec::zeros(mother_n); tile.get()];
        code.mother()
            .encode_batch_into(&mother_messages, &mut workspace, &mut into)
            .unwrap();
        assert_eq!(into, whole);
    }
    serde_json::json!({"capacity_contract":true})
}

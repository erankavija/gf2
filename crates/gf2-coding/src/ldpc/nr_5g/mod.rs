//! 5G NR LDPC code construction from `@/citation/ThreeGpp2017` Section 5.3.2:
//! base graphs BG1 and BG2 expanded by a lifting size Z from Table 5.3.2-1.
//! Use [`LdpcCode::nr_5g`] for the mother code, [`QuasiCyclicLdpc::nr_5g`]
//! for its quasi-cyclic description, and [`Nr5gRateMatchedCode`] for rate matching.

mod batch;
pub(crate) mod bg1;
pub(crate) mod bg2;
pub mod density_evolution;
mod encode;
pub mod interleaver;
pub mod lifting;

pub use batch::Nr5gRateMatchedBatchDecoder;
pub use lifting::{all_lifting_sizes, is_valid_lifting_size, lifting_set_index};

/// NR base-graph identity, independent of lifting size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NrBaseGraph {
    /// Base graph 1.
    Bg1,
    /// Base graph 2.
    Bg2,
}

impl NrBaseGraph {
    /// The graph of number 1 or 2.
    pub fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::Bg1),
            2 => Some(Self::Bg2),
            _ => None,
        }
    }

    /// The graph number of `@/citation/ThreeGpp2017`, 1 or 2.
    pub fn number(self) -> u8 {
        match self {
            Self::Bg1 => 1,
            Self::Bg2 => 2,
        }
    }

    /// Number of systematic base columns K_b in the mother code.
    pub fn systematic_columns(self) -> usize {
        match self {
            Self::Bg1 => bg1::BG1_KB,
            Self::Bg2 => bg2::BG2_KB,
        }
    }

    /// Number of base columns, including parity.
    pub fn columns(self) -> usize {
        match self {
            Self::Bg1 => bg1::BG1_COLS,
            Self::Bg2 => bg2::BG2_COLS,
        }
    }
}

/// Returns the raw per-`i_LS` shift table for a base graph.
///
/// Entries are the verbatim `V` values from `@/citation/ThreeGpp2017` Table 5.3.2-2
/// (BG1) or Table 5.3.2-3 (BG2) for the given lifting set index `i_ls`:
/// `-1` means "no connection" (zero circulant block); non-negative values
/// are the base shifts **before** the `V mod Z` reduction that
/// [`QuasiCyclicLdpc::nr_5g`] applies for a concrete lifting size.
///
/// External reference data (e.g. the committed `@/citation/Sionna2026` tables
/// under `data/ldpc/nr_5g/`) can be compared bit-exactly against it.
///
/// # Panics
///
/// Panics if `i_ls >= 8`.
pub fn shift_table(base_graph: NrBaseGraph, i_ls: usize) -> Vec<Vec<i16>> {
    assert!(i_ls < 8, "i_ls must be in 0..8, got {i_ls}");
    match base_graph {
        NrBaseGraph::Bg1 => bg1::bg1_raw_shift_table(i_ls)
            .iter()
            .map(|row| row.to_vec())
            .collect(),
        NrBaseGraph::Bg2 => bg2::bg2_raw_shift_table(i_ls)
            .iter()
            .map(|row| row.to_vec())
            .collect(),
    }
}

/// Returns the lifting set index for Z, panicking if Z is invalid.
pub(crate) fn require_lifting_set_index(z: usize) -> usize {
    u16::try_from(z)
        .ok()
        .and_then(lifting::lifting_set_index)
        .unwrap_or_else(|| panic!("Z={z} is not a valid 5G NR lifting size"))
}

/// Applies `V mod Z` to each entry, preserving -1 (no connection).
pub(crate) fn reduce_shifts(table: &[impl AsRef<[i16]>], z: usize) -> Vec<Vec<i32>> {
    table
        .iter()
        .map(|row| {
            row.as_ref()
                .iter()
                .map(|&v| {
                    if v < 0 {
                        -1i32
                    } else {
                        (v as i32) % (z as i32)
                    }
                })
                .collect()
        })
        .collect()
}

/// Returns the `K_b` value used for lifting-size selection per
/// `@/citation/ThreeGpp2017` Section 5.2.2.
///
/// For BG1, `K_b = 22` always. For BG2, `K_b` depends on the input block size
/// `B` (= `target_k` here): `10` for `B > 640`, `9` for `560 < B <= 640`,
/// `8` for `192 < B <= 560`, and `6` for `B <= 192`. The standard selects a
/// larger lifting size (and thus a larger mother code) for small information
/// blocks.
pub fn kb_for_z_selection(base_graph: NrBaseGraph, target_k: usize) -> usize {
    match base_graph {
        NrBaseGraph::Bg1 => bg1::BG1_KB,
        NrBaseGraph::Bg2 => {
            if target_k > 640 {
                10
            } else if target_k > 560 {
                9
            } else if target_k > 192 {
                8
            } else {
                6
            }
        }
    }
}

/// Returns the largest message length `target_k` for which
/// [`QuasiCyclicLdpc::nr_5g_rate_matched`] selects **exactly** the lifting
/// size `z`.
///
/// The `@/citation/ThreeGpp2017` §5.2.2 Z-selection picks the smallest valid `Z` with
/// `K_b' * Z >= target_k`, where `K_b' = `[`kb_for_z_selection`]`(bg, target_k)`
/// depends on `target_k` itself for BG2. Consequently the naive full payload
/// `K_b * Z` does **not** always select `Z` back (e.g. BG2 with `Z = 52`:
/// `target_k = 520 <= 640` gives `K_b' = 9`, whose smallest satisfying lifting
/// size is 72, not 52). This function resolves that fixed point: it returns
/// `K_b' * z` for the largest `K_b'` candidate that is self-consistent — i.e.
/// `kb_for_z_selection(bg, K_b' * z) == K_b'` — so a rate-matched code built
/// with this payload uses exactly the requested `z`. A self-consistent
/// candidate exists for every valid lifting size of both base graphs (BG1 is
/// trivially `22 * z`; BG2 resolves to one of `{10, 9, 8, 6} * z`).
///
/// The exact-`z` guarantee additionally requires `target_n` to satisfy the
/// Z-selection's transmission-budget criterion
/// `target_k + (N_b - K_b - 2) * z >= target_n` (else a larger lifting size is
/// selected). Every code rate `>= 1/3` satisfies it for both base graphs, so
/// the guarantee holds for those rates.
///
/// # Panics
///
/// Panics if `z` is not a valid 5G NR lifting size.
///
/// # Examples
///
/// ```
/// use gf2_coding::ldpc::nr_5g::{max_payload_for_lifting, NrBaseGraph};
/// use gf2_coding::ldpc::QuasiCyclicLdpc;
///
/// // BG1: always the full 22 * Z systematic payload.
/// assert_eq!(max_payload_for_lifting(NrBaseGraph::Bg1, 384), 22 * 384);
///
/// // BG2, Z = 52: the full 10 * 52 = 520 payload would select Z = 72
/// // (kb_for_z = 9 for 520 <= 640); the largest self-consistent payload
/// // is 8 * 52 = 416.
/// assert_eq!(max_payload_for_lifting(NrBaseGraph::Bg2, 52), 416);
/// let rm = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 832, 416).unwrap();
/// assert_eq!(rm.params().lifting_factor, 52);
/// ```
pub fn max_payload_for_lifting(base_graph: NrBaseGraph, z: usize) -> usize {
    assert!(
        z <= u16::MAX as usize && is_valid_lifting_size(z as u16),
        "Z={z} is not a valid 5G NR lifting size"
    );
    // Candidate K_b' values in descending order: BG1 has the constant 22; BG2
    // has the §5.2.2 bands {10, 9, 8, 6}. The first self-consistent candidate
    // yields the largest payload (payload is monotone in K_b').
    let candidates: &[usize] = match base_graph {
        NrBaseGraph::Bg1 => &[bg1::BG1_KB],
        NrBaseGraph::Bg2 => &[10, 9, 8, 6],
    };
    candidates
        .iter()
        .copied()
        // Self-consistency: the §5.2.2 band the payload `kb * z` lands in must
        // be the very K_b' that produced it. Then the Z-selection's constraint
        // `K_b' * Z >= target_k` is tight at Z = z (and fails for every smaller
        // valid lifting size), so the selection lands on exactly z.
        .find(|&kb| kb_for_z_selection(base_graph, kb * z) == kb)
        .map(|kb| kb * z)
        .unwrap_or_else(|| {
            // Unreachable for any valid lifting size: the BG2 bands cover
            // every Z in Table 5.3.2-1 (kb=10 for Z >= 72, kb=9 for Z = 64,
            // kb=8 for 26 <= Z <= 60, kb=6 for Z <= 24); BG1 is constant.
            panic!("no self-consistent K_b for BG{} Z={z}", base_graph.number())
        })
}

use super::flooding_profile::{FloodingProfile, NrFloodingProfile};
use super::{DecoderAlgorithm, DecoderConfig, LdpcCode, LdpcDecoder, QuasiCyclicLdpc};
use crate::llr::Llr;
use crate::traits::block::{validate_length, BlockCode as CanonicalBlockCode, BlockEncoder};
use crate::traits::{DecoderResult, IterativeSoftDecoder, SoftDecoder};
use crate::CodeError;
use gf2_core::gfp::Fp;
use gf2_core::BitVec;

/// Why [`QuasiCyclicLdpc::nr_5g_rate_matched`] builds no code.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NrRateMatchError {
    /// The message is longer than the largest lifting size holds.
    MessageTooLong {
        /// Base graph.
        base_graph: NrBaseGraph,
        /// Requested message length.
        target_k: usize,
        /// Longest message of the base graph.
        limit: usize,
    },
    /// The codeword is longer than the mother code transmits for the message at
    /// the largest lifting size `Z` with `2 * Z <= target_k`.
    CodewordTooLong {
        /// Base graph.
        base_graph: NrBaseGraph,
        /// Requested codeword length.
        target_n: usize,
        /// Longest codeword of the base graph for the message length.
        limit: usize,
    },
    /// The message is shorter than the `2 * Z` systematic bits that rate
    /// matching always punctures.
    MessageTooShort {
        /// Requested message length.
        target_k: usize,
        /// Smallest lifting size `Z`.
        lifting_factor: usize,
    },
}

impl std::fmt::Display for NrRateMatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MessageTooLong {
                base_graph,
                target_k,
                limit,
            } => write!(
                f,
                "message length {target_k} exceeds the {limit} of BG{}",
                base_graph.number()
            ),
            Self::CodewordTooLong {
                base_graph,
                target_n,
                limit,
            } => write!(
                f,
                "codeword length {target_n} exceeds the {limit} of BG{} \
                 for this message length",
                base_graph.number()
            ),
            Self::MessageTooShort {
                target_k,
                lifting_factor,
            } => write!(
                f,
                "message length {target_k} is below the 2 * Z punctured bits (Z={lifting_factor})"
            ),
        }
    }
}

impl std::error::Error for NrRateMatchError {}

// The constructor and profile witnesses share both Z-selection constraints.
pub(crate) fn select_lifting_factor(
    base_graph: NrBaseGraph,
    target_n: usize,
    target_k: usize,
) -> Option<usize> {
    let kb_for_z = kb_for_z_selection(base_graph, target_k);
    let parity_budget = transmitted_columns_beyond_message(base_graph);
    all_lifting_sizes()
        .into_iter()
        .map(usize::from)
        .find(|&z| kb_for_z * z >= target_k && target_k + parity_budget * z >= target_n)
}

/// Base columns transmitted beyond the message: the parity columns less the
/// two punctured systematic ones.
fn transmitted_columns_beyond_message(base_graph: NrBaseGraph) -> usize {
    base_graph.columns() - base_graph.systematic_columns() - 2
}

/// Checks that a lifting size serves the dimensions: `Z` meets the constraints
/// of [`select_lifting_factor`] and rate matching punctures no more than the
/// message, `2 * Z <= target_k`.
fn check_dimensions(
    base_graph: NrBaseGraph,
    target_n: usize,
    target_k: usize,
) -> Result<(), NrRateMatchError> {
    let sizes: Vec<usize> = all_lifting_sizes().into_iter().map(usize::from).collect();
    let limit = kb_for_z_selection(base_graph, target_k) * sizes[sizes.len() - 1];
    if target_k > limit {
        return Err(NrRateMatchError::MessageTooLong {
            base_graph,
            target_k,
            limit,
        });
    }
    let Some(&z) = sizes.iter().rfind(|&&z| 2 * z <= target_k) else {
        return Err(NrRateMatchError::MessageTooShort {
            target_k,
            lifting_factor: sizes[0],
        });
    };
    let limit = target_k + transmitted_columns_beyond_message(base_graph) * z;
    if target_n > limit {
        return Err(NrRateMatchError::CodewordTooLong {
            base_graph,
            target_n,
            limit,
        });
    }
    Ok(())
}

impl QuasiCyclicLdpc {
    /// Creates the 5G NR quasi-cyclic structure of base graph `base_graph`
    /// with lifting size `lifting_factor`: each base entry V becomes
    /// a Z x Z circulant with shift `V mod Z`, or a zero block if V = -1.
    ///
    /// # Panics
    ///
    /// Panics if `lifting_factor` is not a valid 5G NR lifting size.
    pub fn nr_5g(base_graph: NrBaseGraph, lifting_factor: usize) -> Self {
        assert!(
            lifting_factor <= u16::MAX as usize && is_valid_lifting_size(lifting_factor as u16),
            "lifting_factor {lifting_factor} is not a valid 5G NR lifting size"
        );

        let base_matrix = match base_graph {
            NrBaseGraph::Bg1 => bg1::bg1_base_matrix(lifting_factor),
            NrBaseGraph::Bg2 => bg2::bg2_base_matrix(lifting_factor),
        };

        let mut qc = Self::new(base_matrix, lifting_factor);
        qc.constructor_profile = Some(FloodingProfile::Nr5g(NrFloodingProfile::mother(base_graph)));
        qc
    }

    /// Creates a rate-matched 5G NR LDPC code with exact target dimensions.
    ///
    /// Builds the full mother code from the base graph expanded by Z, then
    /// wraps it in an [`Nr5gRateMatchedCode`], which documents the rate
    /// matching.
    ///
    /// Z is the smallest valid lifting size with `K_b' * Z >= target_k`, for
    /// the `K_b'` of [`kb_for_z_selection`], and
    /// `target_k + (N_b - K_b - 2) * Z >= target_n` (enough transmitted bits
    /// after mandatory puncturing of the first 2*Z systematic columns).
    ///
    /// # Errors
    ///
    /// Returns [`NrRateMatchError::MessageTooLong`] or
    /// [`NrRateMatchError::CodewordTooLong`] if no lifting size with
    /// `2 * Z <= target_k` meets the two constraints, and
    /// [`NrRateMatchError::MessageTooShort`] if no lifting size is that small.
    ///
    /// # Panics
    ///
    /// Panics if `target_n <= target_k`.
    ///
    /// # Complexity
    ///
    /// O(N_b * Z) beyond the mother code's expansion.
    pub fn nr_5g_rate_matched(
        base_graph: NrBaseGraph,
        target_n: usize,
        target_k: usize,
    ) -> Result<Nr5gRateMatchedCode, NrRateMatchError> {
        assert!(
            target_n > target_k,
            "target_n ({target_n}) must be greater than target_k ({target_k})"
        );

        // K_b for code dimension: always the maximum for the base graph.
        let kb = base_graph.systematic_columns();
        let nb = base_graph.columns();

        // `@/citation/ThreeGpp2017` Section 5.2.2: K_b for Z selection depends
        // on B (the input block size) for BG2.
        check_dimensions(base_graph, target_n, target_k)?;
        // The largest `Z` with `2 * Z <= target_k` meets both constraints, so
        // the smallest that does punctures no more than the message.
        let z = select_lifting_factor(base_graph, target_n, target_k)
            .expect("checked dimensions have a lifting size");

        let full_k = kb * z;
        let full_n = nb * z;

        let num_filler = full_k - target_k;

        // Mandatory systematic puncturing — first 2*Z columns
        let num_punct_sys = 2 * z;

        let total_parity = full_n - full_k;
        let remaining_sys = full_k - num_filler - num_punct_sys;
        // At least `target_n`: the second constraint of the selection.
        let available_total = remaining_sys + total_parity;

        let num_parity_removed = available_total - target_n;
        let parity_kept = total_parity - num_parity_removed;

        let params = NrRateMatchParams {
            base_graph,
            lifting_factor: z,
            target_n,
            target_k,
            full_k,
            full_n,
            num_shortened: num_filler,
            num_punctured_systematic: num_punct_sys,
            num_punctured_parity: num_parity_removed,
            parity_kept,
            kb,
            nb,
        };

        let mut mother_code = LdpcCode::nr_5g(base_graph, z);
        let base = mother_code
            .quasi_cyclic()
            .and_then(QuasiCyclicLdpc::base_matrix)
            .expect("an NR code keeps its base matrix");
        let encoder = encode::NrQcEncoder::new(&base, kb, z, target_k, num_punct_sys, parity_kept);
        mother_code.flooding_profile = Some(FloodingProfile::Nr5g(
            NrFloodingProfile::rate_matched(base_graph, target_k, z, parity_kept),
        ));

        Ok(Nr5gRateMatchedCode {
            mother_code,
            encoder,
            params,
        })
    }
}

/// Parameters of the `@/citation/ThreeGpp2017` rate matching applied to a 5G NR LDPC code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NrRateMatchParams {
    /// Base graph.
    pub base_graph: NrBaseGraph,
    /// Lifting factor Z_c used for QC expansion.
    pub lifting_factor: usize,
    /// Target codeword length after rate matching.
    pub target_n: usize,
    /// Target message length.
    pub target_k: usize,
    /// Full message length before shortening (K_b * Z).
    pub full_k: usize,
    /// Full codeword length before puncturing (N_b * Z).
    pub full_n: usize,
    /// Number of shortened (filler) systematic columns removed from the end
    /// of the systematic section (= K_b * Z - target_k).
    pub num_shortened: usize,
    /// Number of mandatory punctured systematic columns (always 2 * Z).
    /// These are the first 2*Z columns, per `@/citation/ThreeGpp2017` Section 5.3.2.
    pub num_punctured_systematic: usize,
    /// Number of parity columns removed from the end of the parity section.
    pub num_punctured_parity: usize,
    /// Number of parity columns kept (transmitted).
    pub parity_kept: usize,
    /// K_b: number of systematic base columns in the base graph.
    pub kb: usize,
    /// N_b: total number of base columns in the base graph.
    pub nb: usize,
}

impl NrRateMatchParams {
    /// Returns the effective code rate after rate matching.
    pub fn effective_rate(&self) -> f64 {
        self.target_k as f64 / self.target_n as f64
    }

    /// Returns the number of active (non-shortened, non-punctured) systematic
    /// columns retained in the rate-matched code.
    pub fn active_systematic_bits(&self) -> usize {
        self.full_k - self.num_shortened - self.num_punctured_systematic
    }

    /// Returns the number of transmitted parity bits.
    pub fn transmitted_parity_bits(&self) -> usize {
        self.target_n - self.active_systematic_bits()
    }
}

/// Prior LLR that [`Nr5gRateMatchedCode::prepare_llrs`] writes at filler
/// positions. It stands in for the exact $+\infty$ of a known zero so that
/// filler posteriors stay finite; `tanh` of half of it is below 1 in `f32`.
pub const FILLER_LLR: f32 = 15.0;

/// A 5G NR LDPC code with `@/citation/ThreeGpp2017` rate matching.
///
/// Wraps the full mother code and handles rate matching through LLR
/// initialization rather than H column removal. This preserves the full
/// Tanner graph for proper BP convergence on both BG1 and BG2 codes.
///
/// # Layout
///
/// The mother codeword carries the message in columns `0..target_k`, filler
/// zeros in `target_k..full_k` and parity in `full_k..full_n`. The
/// transmitted word is columns `2Z..target_k` followed by the first
/// `parity_kept` parity columns.
///
/// # Encoding
///
/// Word-wise circulant products of the message blocks give the four core
/// parity blocks in closed form and then only the extension parity blocks
/// that are transmitted, $O(E \lceil Z/64 \rceil)$ word operations for the
/// $E$ base-graph circulants those rows hold.
///
/// # Decoding
///
/// 1. Receive target_n channel LLRs.
/// 2. Map to the full_n LLR vector of the [layout](Self#layout):
///    - Transmitted positions: channel LLR
///    - Filler positions: [`FILLER_LLR`] (known zero)
///    - All other positions: LLR = 0 (no channel info)
/// 3. BP decode on the full mother code H.
/// 4. Extract target_k message bits.
///
/// The [`SoftDecoder`] entry points use [`Nr5gRateMatchedDecoder::new`]'s
/// configuration and [`SOFT_DECODE_MAX_ITERATIONS`]. A
/// [`Nr5gRateMatchedDecoder`] can select another [`DecoderConfig`].
///
/// # Examples
///
/// ```
/// use gf2_coding::ldpc::nr_5g::NrBaseGraph;
/// use gf2_coding::ldpc::QuasiCyclicLdpc;
/// use gf2_coding::traits::block::BlockEncoder;
/// use gf2_core::BitVec;
///
/// let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
/// assert_eq!(rm_code.n(), 256);
/// assert_eq!(rm_code.k(), 121);
///
/// let msg = BitVec::zeros(121);
/// let codeword = rm_code.encode(&msg).unwrap();
/// assert_eq!(codeword.len(), 256);
/// ```
#[derive(Clone)]
pub struct Nr5gRateMatchedCode {
    /// Full mother code (N_b * Z columns, M_b * Z rows).
    mother_code: LdpcCode,
    encoder: encode::NrQcEncoder,
    /// Rate matching parameters.
    params: NrRateMatchParams,
}

impl std::fmt::Debug for Nr5gRateMatchedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nr5gRateMatchedCode")
            .field("mother_code", &self.mother_code)
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

impl Nr5gRateMatchedCode {
    /// Returns the target codeword length (transmitted bits).
    pub fn n(&self) -> usize {
        self.params.target_n
    }

    /// Returns the target message length.
    pub fn k(&self) -> usize {
        self.params.target_k
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }

    /// Returns a reference to the rate matching parameters.
    pub fn params(&self) -> &NrRateMatchParams {
        &self.params
    }

    /// Returns a reference to the full mother code.
    ///
    /// The mother code has n = N_b * Z columns and m = M_b * Z rows.
    /// BP decoding operates on this full code. Its flooding profile describes
    /// this wrapper's rate matching, including filler and punctured positions.
    pub fn mother_code(&self) -> &LdpcCode {
        &self.mother_code
    }

    /// Constructs the full-length LLR vector from target_n channel LLRs.
    ///
    /// - Transmitted positions (the [layout](Self#layout)): channel LLRs
    /// - Filler positions: [`FILLER_LLR`] (known to be zero)
    /// - Punctured & untransmitted positions: LLR = 0 (no info)
    ///
    /// # Panics
    ///
    /// Panics if `channel_llrs.len() != target_n`.
    pub fn prepare_llrs(&self, channel_llrs: &[Llr]) -> Vec<Llr> {
        let mut full_llrs = vec![Llr::zero(); self.params.full_n];
        self.write_known_llrs(channel_llrs, &mut full_llrs);
        full_llrs
    }

    /// Writes the vector of [`Self::prepare_llrs`] to `full_llrs`, replacing
    /// every element.
    ///
    /// # Panics
    ///
    /// Panics if `channel_llrs.len() != target_n` or
    /// `full_llrs.len() != full_n`.
    pub fn prepare_llrs_into(&self, channel_llrs: &[Llr], full_llrs: &mut [Llr]) {
        assert_eq!(
            full_llrs.len(),
            self.params.full_n,
            "Prepared LLR length {} must equal full_n = {}",
            full_llrs.len(),
            self.params.full_n
        );
        full_llrs.fill(Llr::zero());
        self.write_known_llrs(channel_llrs, full_llrs);
    }

    /// Writes the transmitted and filler positions of `full_llrs`, leaving
    /// the punctured and untransmitted positions to the caller's zeros.
    fn write_known_llrs(&self, channel_llrs: &[Llr], full_llrs: &mut [Llr]) {
        assert_eq!(
            channel_llrs.len(),
            self.params.target_n,
            "Channel LLR length {} must equal target_n = {}",
            channel_llrs.len(),
            self.params.target_n
        );

        let p = &self.params;
        let systematic = p.target_k.saturating_sub(p.num_punctured_systematic);
        let start = p.num_punctured_systematic.min(p.target_k);
        let (sys_llrs, parity_llrs) = channel_llrs.split_at(systematic);
        full_llrs[start..p.target_k].copy_from_slice(sys_llrs);
        full_llrs[p.full_k..p.full_k + p.parity_kept].copy_from_slice(parity_llrs);
        full_llrs[p.target_k..p.full_k].fill(Llr::new(FILLER_LLR));
    }

    /// Replaces `message` with the target_k bits at positions `0..target_k`
    /// of a decoded mother codeword, the word of
    /// [`Nr5gRateMatchedDecoder`]'s `decode_iterative`.
    fn natural_order_message_into(&self, decoded_codeword: &BitVec, message: &mut BitVec) {
        message.resize(self.params.target_k, false);
        message.copy_bits(0, decoded_codeword, 0, self.params.target_k);
    }

    /// Runs a mother-code decoder and projects its decision into the transmitted
    /// message coordinates, preserving the mother code's convergence metadata.
    fn decode_with(
        &self,
        channel_llrs: &[Llr],
        decode: impl FnOnce(&[Llr]) -> DecoderResult,
    ) -> DecoderResult {
        let mut result = decode(&self.prepare_llrs(channel_llrs));
        result.decoded_bits = self.extract_message(&result.decoded_bits);
        result
    }

    /// Extracts target_k message bits from a full decoded codeword.
    ///
    /// The message is the first target_k bits of the [layout](Self#layout).
    ///
    /// # Panics
    ///
    /// Panics if `decoded_codeword.len() < target_k`.
    pub fn extract_message(&self, decoded_codeword: &BitVec) -> BitVec {
        let mut msg = BitVec::new();
        self.natural_order_message_into(decoded_codeword, &mut msg);
        msg
    }
}

impl BlockEncoder for Nr5gRateMatchedCode {
    fn encode(&self, message: &BitVec) -> Result<BitVec, CodeError> {
        validate_length(self.k(), message.len())?;
        Ok(self.encoder.encode(message))
    }

    fn encode_into(&self, message: &BitVec, codeword: &mut BitVec) -> Result<(), CodeError> {
        validate_length(self.n(), codeword.len())?;
        let encoded = self.encode(message)?;
        codeword.copy_bits(0, &encoded, 0, self.n());
        Ok(())
    }
}

impl CanonicalBlockCode for Nr5gRateMatchedCode {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Self::Symbol {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        Nr5gRateMatchedCode::k(self)
    }

    fn n(&self) -> usize {
        Nr5gRateMatchedCode::n(self)
    }
}

impl SoftDecoder for Nr5gRateMatchedCode {
    fn k(&self) -> usize {
        self.params.target_k
    }

    fn n(&self) -> usize {
        self.params.target_n
    }

    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode_soft_with_result(llrs).decoded_bits
    }

    /// Reports the [`Nr5gRateMatchedDecoder::decode_iterative`] result at
    /// [`SOFT_DECODE_MAX_ITERATIONS`].
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        Nr5gRateMatchedDecoder::new(self.clone()).decode_iterative(llrs, SOFT_DECODE_MAX_ITERATIONS)
    }
}

/// Belief-propagation iteration cap for [`SoftDecoder`] on [`LdpcDecoder`]
/// and the rate-matched NR types. [`IterativeSoftDecoder`] and
/// [`LdpcDecoder::decode_to_codeword`] accept a caller-selected cap.
pub const SOFT_DECODE_MAX_ITERATIONS: usize = 50;

/// The configuration of the rate-matched decoders' `new`: normalized min-sum
/// at 0.75 with early termination.
fn default_config() -> DecoderConfig {
    DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true)
}

/// Iterative BP decoder for rate-matched 5G NR LDPC codes.
///
/// Wraps an [`LdpcDecoder`] operating on the full mother code, with
/// rate-matching preprocessing (LLR mapping) and postprocessing (message
/// extraction).
pub struct Nr5gRateMatchedDecoder {
    /// The rate-matched code (owns mother code, encoder, params).
    rm_code: Nr5gRateMatchedCode,
    /// Inner LDPC decoder operating on the full mother code.
    inner: LdpcDecoder,
}

impl std::fmt::Debug for Nr5gRateMatchedDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nr5gRateMatchedDecoder")
            .field("rm_code", &self.rm_code)
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Nr5gRateMatchedDecoder {
    /// Creates a decoder with normalized min-sum (α=0.75) and early termination.
    ///
    /// # Complexity
    ///
    /// O(nnz(H)) for building the inner decoder's Tanner graph adjacency.
    pub fn new(rm_code: Nr5gRateMatchedCode) -> Self {
        Self::with_config(rm_code, default_config())
    }

    /// Creates a decoder with the given mother-code decoder configuration.
    pub fn with_config(rm_code: Nr5gRateMatchedCode, config: DecoderConfig) -> Self {
        let inner = LdpcDecoder::with_config(rm_code.mother_code.clone(), config);
        Self { rm_code, inner }
    }

    /// The configuration the mother-code decoder runs with, which a sweep's
    /// [`LinkIdentity`](crate::simulation::LinkIdentity) takes as its decoder.
    #[must_use]
    pub fn config(&self) -> DecoderConfig {
        self.inner.config()
    }

    /// Returns the target codeword length.
    pub fn n(&self) -> usize {
        self.rm_code.n()
    }

    /// Returns the target message length.
    pub fn k(&self) -> usize {
        self.rm_code.k()
    }

    /// Returns a reference to the rate matching parameters.
    pub fn params(&self) -> &NrRateMatchParams {
        self.rm_code.params()
    }

    /// Returns a reference to the underlying rate-matched code.
    pub fn code(&self) -> &Nr5gRateMatchedCode {
        &self.rm_code
    }
}

impl SoftDecoder for Nr5gRateMatchedDecoder {
    fn k(&self) -> usize {
        self.rm_code.k()
    }

    fn n(&self) -> usize {
        self.rm_code.n()
    }

    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode_soft_with_result(llrs).decoded_bits
    }

    /// Runs the configured mother-code decoder at [`SOFT_DECODE_MAX_ITERATIONS`]
    /// in a fresh workspace and reports its outcome before message extraction.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        self.rm_code
            .decode_with(llrs, |full| self.inner.decode_soft_with_result(full))
    }
}

impl IterativeSoftDecoder for Nr5gRateMatchedDecoder {
    /// The cap of zero behaves as in [`LdpcDecoder::decode_codeword_into`], over
    /// the de-rate-matched mother-code LLRs.
    fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
        self.rm_code.decode_with(llrs, |full| {
            self.inner.decode_to_codeword(full, max_iterations)
        })
    }

    fn last_iteration_count(&self) -> usize {
        self.inner.last_iteration_count()
    }

    fn reset(&mut self) {
        self.inner.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldpc::LdpcCode;

    /// The default decoder leaves the beliefs of the factor it reports, and
    /// the next representable factor leaves others.
    #[test]
    fn the_default_decoder_reports_the_factor_it_uses() {
        let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let llrs: Vec<Llr> = (0..code.n())
            .map(|i| Llr::new(((i * 37 % 23) as f32 - 8.0) * 0.3))
            .collect();
        let beliefs = |mut decoder: Nr5gRateMatchedDecoder| {
            decoder.decode_iterative(&llrs, 3);
            let posterior = decoder.inner.posterior_llrs().iter();
            posterior
                .map(|llr| llr.value().to_bits())
                .collect::<Vec<_>>()
        };
        let default = Nr5gRateMatchedDecoder::new(code.clone());
        let reported = default.config();
        let DecoderAlgorithm::NormalizedMinSum(alpha) = reported.algorithm() else {
            panic!("{reported:?}");
        };
        let with_factor = |alpha| {
            let algorithm = DecoderAlgorithm::NormalizedMinSum(alpha);
            let config = DecoderConfig::new(algorithm, reported.early_termination());
            beliefs(Nr5gRateMatchedDecoder::with_config(code.clone(), config))
        };
        let used = beliefs(default);
        assert_eq!(used, with_factor(alpha));
        assert_ne!(used, with_factor(alpha.next_up()));
    }

    #[test]
    fn test_nr_5g_bg2_z2_dimensions() {
        let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, 2);
        assert_eq!(qc.base_rows(), 42);
        assert_eq!(qc.base_cols(), 52);
        assert_eq!(qc.expansion_factor(), 2);
        assert_eq!(qc.expanded_rows(), 84);
        assert_eq!(qc.expanded_cols(), 104);
    }

    #[test]
    fn test_nr_5g_bg1_z2_dimensions() {
        let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg1, 2);
        assert_eq!(qc.base_rows(), 46);
        assert_eq!(qc.base_cols(), 68);
        assert_eq!(qc.expansion_factor(), 2);
        assert_eq!(qc.expanded_rows(), 92);
        assert_eq!(qc.expanded_cols(), 136);
    }

    #[test]
    fn test_nr_5g_bg2_z384_dimensions() {
        let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, 384);
        assert_eq!(qc.base_rows(), 42);
        assert_eq!(qc.base_cols(), 52);
        assert_eq!(qc.expansion_factor(), 384);
        assert_eq!(qc.expanded_rows(), 42 * 384);
        assert_eq!(qc.expanded_cols(), 52 * 384);
    }

    #[test]
    fn test_nr_5g_bg1_z384_dimensions() {
        let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg1, 384);
        assert_eq!(qc.base_rows(), 46);
        assert_eq!(qc.base_cols(), 68);
        assert_eq!(qc.expansion_factor(), 384);
    }

    #[test]
    fn only_the_two_graph_numbers_name_a_base_graph() {
        for number in 0..=u8::MAX {
            let graph = NrBaseGraph::from_number(number);
            assert_eq!(graph.is_some(), matches!(number, 1 | 2), "{number}");
            assert!(graph.is_none_or(|graph| graph.number() == number));
        }
    }

    #[test]
    #[should_panic(expected = "not a valid 5G NR lifting size")]
    fn test_nr_5g_invalid_lifting_factor() {
        QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, 100);
    }

    #[test]
    #[should_panic(expected = "not a valid 5G NR lifting size")]
    fn test_lifting_set_index_rejects_truncated_size() {
        require_lifting_set_index(usize::from(u16::MAX) + 3);
    }

    #[test]
    #[should_panic(expected = "not a valid 5G NR lifting size")]
    fn test_nr_5g_rejects_truncated_lifting_factor() {
        QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, usize::from(u16::MAX) + 3);
    }

    #[test]
    fn test_nr_5g_bg2_z2_valid_code() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 2);
        assert_eq!(code.n(), 104);
        assert_eq!(code.m(), 84);
        assert_eq!(code.k(), 20);
    }

    #[test]
    fn test_nr_5g_bg2_z52_valid_code() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 52);
        assert_eq!(code.n(), 52 * 52);
        assert_eq!(code.m(), 42 * 52);
        assert_eq!(code.k(), 10 * 52);
    }

    #[test]
    fn test_nr_5g_bg2_zero_codeword_is_valid() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 2);
        let zero = gf2_core::BitVec::zeros(code.n());
        assert!(code.is_valid_codeword(&zero));
    }

    #[test]
    fn test_nr_5g_bg1_zero_codeword_is_valid() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg1, 2);
        let zero = gf2_core::BitVec::zeros(code.n());
        assert!(code.is_valid_codeword(&zero));
    }

    #[test]
    fn test_nr_5g_bg2_z7_zero_codeword() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 7);
        let zero = gf2_core::BitVec::zeros(code.n());
        assert!(code.is_valid_codeword(&zero));
    }

    #[test]
    fn test_nr_5g_bg1_z7_zero_codeword() {
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg1, 7);
        let zero = gf2_core::BitVec::zeros(code.n());
        assert!(code.is_valid_codeword(&zero));
    }

    #[test]
    fn test_nr_5g_bg2_all_lifting_sizes() {
        for z in all_lifting_sizes() {
            let z = z as usize;
            let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, z);
            assert_eq!(qc.expansion_factor(), z, "Z={z}: expansion factor mismatch");
            assert_eq!(qc.base_rows(), 42, "Z={z}: wrong base rows");
            assert_eq!(qc.base_cols(), 52, "Z={z}: wrong base cols");
        }
    }

    #[test]
    fn test_nr_5g_bg1_all_lifting_sizes() {
        for z in all_lifting_sizes() {
            let z = z as usize;
            let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg1, z);
            assert_eq!(qc.expansion_factor(), z, "Z={z}: expansion factor mismatch");
            assert_eq!(qc.base_rows(), 46, "Z={z}: wrong base rows");
            assert_eq!(qc.base_cols(), 68, "Z={z}: wrong base cols");
        }
    }

    #[test]
    fn test_nr_5g_bg2_shifts_in_range() {
        for z in [2u16, 3, 5, 7, 52, 384] {
            let matrix = bg2::bg2_base_matrix(z as usize);
            for (r, row) in matrix.iter().enumerate() {
                for (c, &val) in row.iter().enumerate() {
                    if val >= 0 {
                        assert!(
                            (val as usize) < z as usize,
                            "BG2 Z={z} shift at ({r},{c}) = {val} >= Z"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_nr_5g_bg1_shifts_in_range() {
        for z in [2u16, 3, 7, 384] {
            let matrix = bg1::bg1_base_matrix(z as usize);
            for (r, row) in matrix.iter().enumerate() {
                for (c, &val) in row.iter().enumerate() {
                    if val >= 0 {
                        assert!(
                            (val as usize) < z as usize,
                            "BG1 Z={z} shift at ({r},{c}) = {val} >= Z"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_bg2_core_matrix_fully_connected() {
        let matrix = bg2::bg2_base_matrix(384);
        for (r, row) in matrix.iter().enumerate().take(4) {
            let non_neg_count = row.iter().filter(|&&v| v >= 0).count();
            assert!(
                non_neg_count > 5,
                "BG2 core row {r} has only {non_neg_count} non-negative entries"
            );
        }
    }

    #[test]
    fn test_bg2_extension_has_identity_diagonal() {
        for z in [2u16, 52, 384] {
            let matrix = bg2::bg2_base_matrix(z as usize);
            // Extension rows 4..39 should have at least one parity entry
            for (r, row) in matrix.iter().enumerate().take(40).skip(4) {
                let has_parity = row[bg2::BG2_KB..].iter().any(|&v| v >= 0);
                assert!(
                    has_parity,
                    "BG2 Z={z} extension row {r} missing parity entry"
                );
            }
        }
    }

    #[test]
    fn test_bg1_dimensions() {
        let matrix = bg1::bg1_base_matrix(384);
        assert_eq!(matrix.len(), bg1::BG1_ROWS);
        for row in &matrix {
            assert_eq!(row.len(), bg1::BG1_COLS);
        }
    }

    #[test]
    fn test_bg2_dimensions() {
        let matrix = bg2::bg2_base_matrix(384);
        assert_eq!(matrix.len(), bg2::BG2_ROWS);
        for row in &matrix {
            assert_eq!(row.len(), bg2::BG2_COLS);
        }
    }

    #[test]
    fn test_rate_matched_bg2_256_121_exact_dimensions() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 256, "n mismatch");
        assert_eq!(rm_code.k(), 121, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg2);
        assert_eq!(params.lifting_factor, 22);
        assert_eq!(params.full_k, 220); // 10 * 22
        assert_eq!(params.full_n, 1144); // 52 * 22
        assert_eq!(params.num_shortened, 99); // 220 - 121
        assert_eq!(params.num_punctured_systematic, 44); // 2 * 22
        assert_eq!(params.num_punctured_parity, 745); // 924 - 179
        assert_eq!(params.target_n, 256);
        assert_eq!(params.target_k, 121);
        assert_eq!(params.active_systematic_bits(), 77); // 220 - 99 - 44
        assert_eq!(params.transmitted_parity_bits(), 179);
    }

    #[test]
    fn test_rate_matched_bg2_256_49_exact_dimensions() {
        // By the §5.2.2 K_b rules, target_k=49 <= 192 so K_b_for_z=6,
        // smallest Z with 6*Z >= 49 is Z=9.
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 49).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 256, "n mismatch");
        assert_eq!(rm_code.k(), 49, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg2);
        assert_eq!(params.lifting_factor, 9); // Z=9 via K_b_for_z=6
        assert_eq!(params.full_k, 90); // 10 * 9
        assert_eq!(params.full_n, 468); // 52 * 9
        assert_eq!(params.num_shortened, 41); // 90 - 49
        assert_eq!(params.num_punctured_systematic, 18); // 2 * 9
        assert_eq!(params.active_systematic_bits(), 31); // 90 - 41 - 18
        assert_eq!(params.transmitted_parity_bits(), 225);
    }

    #[test]
    fn test_rate_matched_bg2_625_225_exact_dimensions() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 625, 225).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 625, "n mismatch");
        assert_eq!(rm_code.k(), 225, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg2);
        assert_eq!(params.lifting_factor, 30);
        assert_eq!(params.full_k, 300);
        assert_eq!(params.num_shortened, 75);
        assert_eq!(params.num_punctured_systematic, 60); // 2 * 30
        assert_eq!(params.active_systematic_bits(), 165); // 300 - 75 - 60
        assert_eq!(params.transmitted_parity_bits(), 460);
    }

    #[test]
    fn test_rate_matched_bg2_1024_441_exact_dimensions() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 1024, 441).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 1024, "n mismatch");
        assert_eq!(rm_code.k(), 441, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg2);
        assert_eq!(params.lifting_factor, 56);
        assert_eq!(params.full_k, 560);
        assert_eq!(params.num_shortened, 119);
        assert_eq!(params.num_punctured_systematic, 112); // 2 * 56
        assert_eq!(params.active_systematic_bits(), 329); // 560 - 119 - 112
        assert_eq!(params.transmitted_parity_bits(), 695);
    }

    #[test]
    fn test_rate_matched_bg1_1024_640_exact_dimensions() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg1, 1024, 640).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 1024, "n mismatch");
        assert_eq!(rm_code.k(), 640, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg1);
        assert_eq!(params.lifting_factor, 30);
        assert_eq!(params.full_k, 660); // 22 * 30
        assert_eq!(params.num_shortened, 20);
        assert_eq!(params.num_punctured_systematic, 60); // 2 * 30
        assert_eq!(params.active_systematic_bits(), 580); // 660 - 20 - 60
        assert_eq!(params.transmitted_parity_bits(), 444);
    }

    #[test]
    fn test_rate_matched_bg1_4096_3249_exact_dimensions() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg1, 4096, 3249).unwrap();
        let params = rm_code.params();
        assert_eq!(rm_code.n(), 4096, "n mismatch");
        assert_eq!(rm_code.k(), 3249, "k mismatch");
        assert_eq!(params.base_graph, NrBaseGraph::Bg1);
        assert_eq!(params.lifting_factor, 160);
        assert_eq!(params.full_k, 3520); // 22 * 160
        assert_eq!(params.num_shortened, 271);
        assert_eq!(params.num_punctured_systematic, 320); // 2 * 160
        assert_eq!(params.active_systematic_bits(), 2929); // 3520 - 271 - 320
        assert_eq!(params.transmitted_parity_bits(), 1167);
    }

    #[test]
    fn test_kb_for_z_selection_bands() {
        // BG1: constant 22 regardless of block size.
        for k in [1usize, 192, 193, 560, 561, 640, 641, 8448] {
            assert_eq!(
                kb_for_z_selection(NrBaseGraph::Bg1, k),
                22,
                "BG1 K_b' at k={k}"
            );
        }
        // BG2: the §5.2.2 bands with exact boundary semantics (>, not >=).
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 641), 10);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 640), 9);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 561), 9);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 560), 8);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 193), 8);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 192), 6);
        assert_eq!(kb_for_z_selection(NrBaseGraph::Bg2, 1), 6);
    }

    #[test]
    fn test_max_payload_self_consistent_for_all_z_both_bgs() {
        // For every valid lifting size and both base graphs, the returned
        // payload's own K_b' band must reproduce the K_b' that built it (the
        // fixed point that makes the Z-selection land on exactly z).
        for bg in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
            for z in all_lifting_sizes() {
                let z = z as usize;
                let payload = max_payload_for_lifting(bg, z);
                let kb = payload / z;
                assert_eq!(payload % z, 0, "{bg:?} Z={z}: payload {payload} not kb*z");
                assert_eq!(
                    kb_for_z_selection(bg, payload),
                    kb,
                    "{bg:?} Z={z}: payload {payload} is not self-consistent"
                );
            }
        }
    }

    /// The parity part of H is $[B, 0; C, I]$, columns split at the end of
    /// the core, with an invertible $4Z \times
    /// 4Z$ core $B$ for every lifting size of both base graphs, so
    /// the parity of a systematic part is unique and the
    /// [layout](Nr5gRateMatchedCode#layout) is the `@/citation/ThreeGpp2017`
    /// one, columns `0..full_k` systematic.
    #[test]
    fn test_parity_part_is_invertible_lower_block_triangular_for_all_z() {
        for bg in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
            let kb = if bg == NrBaseGraph::Bg1 {
                bg1::BG1_KB
            } else {
                bg2::BG2_KB
            };
            for z in all_lifting_sizes() {
                let z = z as usize;
                let (core_lo, core_hi) = (kb * z, (kb + 4) * z);
                let mut core = gf2_core::BitMatrix::zeros(4 * z, 4 * z);
                for (row, col) in QuasiCyclicLdpc::nr_5g(bg, z).to_edges() {
                    if col < core_lo {
                        continue;
                    }
                    if row < 4 * z {
                        assert!(
                            col < core_hi,
                            "{bg:?} Z={z}: core row {row} reaches column {col}"
                        );
                        core.set(row, col - core_lo, true);
                    } else if col >= core_hi {
                        assert_eq!(
                            col - core_hi,
                            row - 4 * z,
                            "{bg:?} Z={z}: extension row {row} column {col}"
                        );
                    }
                }
                assert!(core.inv().is_some(), "{bg:?} Z={z}: singular core");
            }
        }
    }

    /// For every lifting size of both base graphs and transmitted parity
    /// lengths around the word and block boundaries, the rate-matched word
    /// is the [layout](Nr5gRateMatchedCode#layout) of the one mother
    /// codeword whose systematic part is the filler-padded message.
    #[test]
    fn test_encode_is_the_layout_of_the_unique_mother_codeword_for_all_z() {
        use crate::traits::block::BlockEncoder;
        for bg in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
            let (kb, nb) = if bg == NrBaseGraph::Bg1 {
                (bg1::BG1_KB, bg1::BG1_COLS)
            } else {
                (bg2::BG2_KB, bg2::BG2_COLS)
            };
            for z in all_lifting_sizes() {
                let z = z as usize;
                let k = max_payload_for_lifting(bg, z) - (z % 3);
                let total_parity = (nb - kb) * z;
                let systematic = k - 2 * z;
                let widest =
                    QuasiCyclicLdpc::nr_5g_rate_matched(bg, systematic + total_parity, k).unwrap();
                assert_eq!(widest.params().lifting_factor, z);
                let message = BitVec::random_seeded(k, (bg.number() as u64) << 32 | z as u64);
                let wide = widest.encode(&message).unwrap();

                let full_k = kb * z;
                let mut mother = BitVec::zeros(nb * z);
                mother.copy_bits(0, &message, 0, k);
                mother.copy_bits(full_k, &wide, systematic, total_parity);
                assert_eq!(
                    widest.mother_code().syndrome(&mother).count_ones(),
                    0,
                    "{bg:?} Z={z}"
                );

                for parity_kept in [
                    2 * z + 1,
                    2 * z + 63,
                    2 * z + 64,
                    2 * z + 65,
                    4 * z,
                    4 * z + 1,
                ] {
                    let code = QuasiCyclicLdpc::nr_5g_rate_matched(bg, systematic + parity_kept, k)
                        .unwrap();
                    let mut expected = BitVec::zeros(systematic + parity_kept);
                    expected.copy_bits(0, &wide, 0, systematic + parity_kept);
                    assert_eq!(
                        code.encode(&message).unwrap(),
                        expected,
                        "{bg:?} Z={z} parity {parity_kept}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_max_payload_realizes_exact_z() {
        for bg in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
            for z in all_lifting_sizes() {
                let z = z as usize;
                let k = max_payload_for_lifting(bg, z);
                assert_eq!(
                    select_lifting_factor(bg, 2 * k, k),
                    Some(z),
                    "{bg:?} Z={z}: payload {k} must realize exactly Z"
                );
            }
        }
    }

    #[test]
    fn test_prepare_llrs_writes_filler_llr_at_every_filler_position() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let channel = Llr::new(-1.0);
        let full_llrs = rm_code.prepare_llrs(&[channel; 256]);
        let count = |value: Llr| full_llrs.iter().filter(|&&llr| llr == value).count();
        assert_eq!(count(Llr::new(FILLER_LLR)), rm_code.params().num_shortened);
        assert_eq!(count(channel), 256);
    }

    #[test]
    fn test_prepare_llrs_into_replaces_every_element() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let channel: Vec<Llr> = (0..256).map(|i| Llr::new(i as f32 - 100.5)).collect();
        let mut full_llrs = vec![Llr::new(f32::NAN); rm_code.params().full_n];
        rm_code.prepare_llrs_into(&channel, &mut full_llrs);
        assert_eq!(full_llrs, rm_code.prepare_llrs(&channel));
    }

    fn assert_bp_converges_rate_matched(
        bg: NrBaseGraph,
        target_n: usize,
        target_k: usize,
        label: &str,
    ) {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(bg, target_n, target_k).unwrap();
        let mut decoder = Nr5gRateMatchedDecoder::new(rm_code);
        // All-zero codeword: positive LLR means "likely 0"
        let llrs: Vec<Llr> = vec![Llr::new(10.0); target_n];
        let result = decoder.decode_iterative(&llrs, 50);
        assert!(
            result.converged,
            "{label}: BP did not converge in 50 iterations"
        );
        assert!(
            result.syndrome_check_passed,
            "{label}: syndrome check failed after convergence"
        );
    }

    #[test]
    fn test_rate_matched_bg2_256_121_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg2, 256, 121, "BG2 (256,121)");
    }

    #[test]
    fn test_rate_matched_bg2_256_49_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg2, 256, 49, "BG2 (256,49)");
    }

    #[test]
    fn test_rate_matched_bg2_625_225_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg2, 625, 225, "BG2 (625,225)");
    }

    #[test]
    fn test_rate_matched_bg2_1024_441_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg2, 1024, 441, "BG2 (1024,441)");
    }

    #[test]
    fn test_rate_matched_bg1_1024_640_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg1, 1024, 640, "BG1 (1024,640)");
    }

    #[test]
    fn test_rate_matched_bg1_4096_3249_bp_converges() {
        assert_bp_converges_rate_matched(NrBaseGraph::Bg1, 4096, 3249, "BG1 (4096,3249)");
    }

    #[test]
    fn test_rate_matched_bg2_256_121_zero_encode() {
        use crate::traits::block::BlockEncoder;
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let msg = BitVec::zeros(121);
        let cw = rm_code.encode(&msg).unwrap();
        assert_eq!(cw.len(), 256);
        // All-zero message should produce all-zero codeword (linear code)
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_rate_matched_bg1_1024_640_zero_encode() {
        use crate::traits::block::BlockEncoder;
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg1, 1024, 640).unwrap();
        let msg = BitVec::zeros(640);
        let cw = rm_code.encode(&msg).unwrap();
        assert_eq!(cw.len(), 1024);
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_rate_matched_effective_rate() {
        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let rate = rm_code.rate();
        assert!(
            (rate - 121.0 / 256.0).abs() < 1e-6,
            "Expected rate ~0.473, got {rate}"
        );
    }

    #[test]
    fn dimensions_no_lifting_size_serves_are_rejected() {
        let error = |bg, n, k| QuasiCyclicLdpc::nr_5g_rate_matched(bg, n, k).err();
        for (base_graph, target_n, target_k, limit) in [
            (NrBaseGraph::Bg1, 10_000, 9_000, 8_448),
            (NrBaseGraph::Bg2, 5_000, 4_000, 3_840),
        ] {
            assert_eq!(
                error(base_graph, target_n, target_k),
                Some(NrRateMatchError::MessageTooLong {
                    base_graph,
                    target_k,
                    limit
                })
            );
        }
        for (base_graph, target_n, target_k, limit) in [
            (NrBaseGraph::Bg1, 26_000, 8_448, 25_344),
            (NrBaseGraph::Bg2, 19_201, 3_840, 19_200),
        ] {
            assert_eq!(
                error(base_graph, target_n, target_k),
                Some(NrRateMatchError::CodewordTooLong {
                    base_graph,
                    target_n,
                    limit
                })
            );
            assert_eq!(error(base_graph, limit, target_k), None);
        }
    }

    /// The punctured `2 * Z` bits bound the lifting size by the message, below
    /// the largest one for `k < 768`.
    #[test]
    fn the_reported_codeword_limit_builds_and_one_beyond_fails() {
        let build = QuasiCyclicLdpc::nr_5g_rate_matched;
        for base_graph in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
            for target_k in [4, 5, 100, 767, 768, 3_840] {
                let limit = match build(base_graph, 1_000_000, target_k).err() {
                    Some(NrRateMatchError::CodewordTooLong { limit, .. }) => limit,
                    other => panic!("{base_graph:?} k={target_k}: {other:?}"),
                };
                let code = build(base_graph, limit, target_k).unwrap();
                assert_eq!((code.n(), code.k()), (limit, target_k));
                assert_eq!(
                    build(base_graph, limit + 1, target_k).err(),
                    Some(NrRateMatchError::CodewordTooLong {
                        base_graph,
                        target_n: limit + 1,
                        limit
                    })
                );
            }
            for (target_n, target_k) in [(10, 3), (1_000_000, 3), (1_000_000, 0)] {
                assert_eq!(
                    build(base_graph, target_n, target_k).err(),
                    Some(NrRateMatchError::MessageTooShort {
                        target_k,
                        lifting_factor: 2
                    })
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "target_n")]
    fn test_rate_matched_n_le_k() {
        QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 100, 200).unwrap();
    }

    #[test]
    fn test_bg2_specific_shift_values() {
        // Z=384 belongs to lifting set 1 (384 = 3 * 2^7, base factor 3)
        let matrix = bg2::bg2_base_matrix(384);
        assert_eq!(matrix[0][0], 174);
        assert_eq!(matrix[0][1], 97);
        assert_eq!(matrix[0][9], 172);

        // Also verify i_LS=0 (Z=256 = 2 * 2^7, base factor 2)
        let matrix0 = bg2::bg2_base_matrix(256);
        assert_eq!(matrix0[0][0], 9);
        assert_eq!(matrix0[0][1], 117);
    }

    #[test]
    fn test_bg1_specific_shift_values() {
        // Z=384 belongs to lifting set 1 (384 = 3 * 2^7, base factor 3)
        let matrix = bg1::bg1_base_matrix(384);
        assert_eq!(matrix[0][0], 307);
        assert_eq!(matrix[0][22], 1);
        assert_eq!(matrix[1][23], 0);
        assert_eq!(matrix[2][24], 0);
        assert_eq!(matrix[45][67], 0);

        // Also verify i_LS=0 (Z=256 = 2 * 2^7, base factor 2)
        let matrix0 = bg1::bg1_base_matrix(256);
        assert_eq!(matrix0[0][0], 250);
    }

    #[test]
    fn test_bg2_shifts_mod_z() {
        let matrix = bg2::bg2_base_matrix(2);
        for row in &matrix {
            for &val in row {
                if val >= 0 {
                    assert!(val == 0 || val == 1, "Shift {val} not in {{0,1}} for Z=2");
                }
            }
        }
    }

    #[test]
    fn test_bg1_shifts_mod_z() {
        let matrix = bg1::bg1_base_matrix(2);
        for row in &matrix {
            for &val in row {
                if val >= 0 {
                    assert!(val == 0 || val == 1, "Shift {val} not in {{0,1}} for Z=2");
                }
            }
        }
    }

    #[test]
    fn test_bg2_edge_count_z2() {
        let qc = QuasiCyclicLdpc::nr_5g(NrBaseGraph::Bg2, 2);
        let edges = qc.to_edges();
        let matrix = bg2::bg2_base_matrix(2);
        let non_neg_count: usize = matrix
            .iter()
            .map(|row| row.iter().filter(|&&v| v >= 0).count())
            .sum();
        assert_eq!(edges.len(), non_neg_count * 2);
    }

    #[test]
    fn test_bg2_rows_40_41_have_entries() {
        let matrix = bg2::bg2_base_matrix(384);
        let row40_nneg: usize = matrix[40].iter().filter(|&&v| v >= 0).count();
        let row41_nneg: usize = matrix[41].iter().filter(|&&v| v >= 0).count();
        assert!(row40_nneg >= 2, "Row 40 should have >= 2 non-neg entries");
        assert!(row41_nneg >= 2, "Row 41 should have >= 2 non-neg entries");
    }

    #[test]
    fn test_rate_matched_params_consistency() {
        let cases: &[(NrBaseGraph, usize, usize)] = &[
            (NrBaseGraph::Bg2, 256, 121),
            (NrBaseGraph::Bg2, 256, 49),
            (NrBaseGraph::Bg2, 625, 225),
            (NrBaseGraph::Bg2, 1024, 441),
            (NrBaseGraph::Bg1, 1024, 640),
            (NrBaseGraph::Bg1, 4096, 3249),
        ];
        for &(bg, n, k) in cases {
            let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(bg, n, k).unwrap();
            let params = rm_code.params();
            assert_eq!(rm_code.n(), n);
            assert_eq!(rm_code.k(), k);
            assert_eq!(
                params.active_systematic_bits() + params.transmitted_parity_bits(),
                n,
                "{bg:?} ({n},{k}): active_sys + parity != target_n"
            );
            assert_eq!(
                params.num_punctured_systematic,
                2 * params.lifting_factor,
                "{bg:?} ({n},{k}): punctured_systematic != 2*Z"
            );
            assert_eq!(
                params.num_shortened,
                params.full_k - k,
                "{bg:?} ({n},{k}): shortened != full_k - target_k"
            );
        }
    }

    fn ber_acceptance(
        bg: NrBaseGraph,
        target_n: usize,
        target_k: usize,
        eb_n0_db: f64,
        max_ber: f64,
        num_frames: usize,
        label: &str,
    ) {
        use crate::simulation::{BpskAwgnChannel, ChannelModel};
        use crate::traits::block::BlockEncoder;
        use rand::Rng;

        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(bg, target_n, target_k).unwrap();
        let mut decoder = Nr5gRateMatchedDecoder::new(
            QuasiCyclicLdpc::nr_5g_rate_matched(bg, target_n, target_k).unwrap(),
        );

        let rate = rm_code.rate();
        let channel = BpskAwgnChannel;
        let mut rng = rand::thread_rng();

        let mut total_bits = 0usize;
        let mut bit_errors = 0usize;
        let mut frame_errors = 0usize;
        let mut frames_decoded = 0usize;

        for _ in 0..num_frames {
            let mut msg = BitVec::zeros(target_k);
            for i in 0..target_k {
                if rng.gen_bool(0.5) {
                    msg.set(i, true);
                }
            }

            let codeword = rm_code.encode(&msg).unwrap();
            assert_eq!(codeword.len(), target_n);

            let llrs =
                channel.transmit_and_demodulate(&codeword, crate::EbN0Db(eb_n0_db), rate, &mut rng);

            let result = decoder.decode_iterative(&llrs, 50);

            if result.converged {
                frames_decoded += 1;
            }

            let mut frame_has_error = false;
            for i in 0..target_k {
                if result.decoded_bits.get(i) != msg.get(i) {
                    bit_errors += 1;
                    frame_has_error = true;
                }
            }
            if frame_has_error {
                frame_errors += 1;
            }
            total_bits += target_k;
        }

        let ber = bit_errors as f64 / total_bits as f64;
        let bler = frame_errors as f64 / num_frames as f64;
        assert!(
            ber < max_ber,
            "{label}: BER = {ber:.2e} exceeds threshold {max_ber:.2e} \
             ({bit_errors}/{total_bits} errors, {num_frames} frames, \
             {frames_decoded}/{num_frames} converged, \
             BLER = {bler:.2e}, Eb/N0 = {eb_n0_db} dB)"
        );
        assert!(
            bler < 1.0,
            "{label}: BLER = 1.0 — no frame decoded correctly at {eb_n0_db} dB"
        );
    }

    #[test]
    fn test_ber_bg2_256_121_6db() {
        ber_acceptance(
            NrBaseGraph::Bg2,
            256,
            121,
            6.0,
            1e-3,
            20,
            "BG2 (256,121) @ 6dB",
        );
    }

    #[test]
    fn test_ber_bg2_256_49_6db() {
        ber_acceptance(
            NrBaseGraph::Bg2,
            256,
            49,
            6.0,
            1e-3,
            20,
            "BG2 (256,49) @ 6dB",
        );
    }

    #[test]
    fn test_ber_bg2_1024_441_6db() {
        ber_acceptance(
            NrBaseGraph::Bg2,
            1024,
            441,
            6.0,
            1e-3,
            10,
            "BG2 (1024,441) @ 6dB",
        );
    }

    #[test]
    fn test_ber_bg2_625_225_6db() {
        ber_acceptance(
            NrBaseGraph::Bg2,
            625,
            225,
            6.0,
            1e-3,
            10,
            "BG2 (625,225) @ 6dB",
        );
    }

    #[test]
    fn test_ber_bg1_1024_640_8db() {
        ber_acceptance(
            NrBaseGraph::Bg1,
            1024,
            640,
            8.0,
            1e-3,
            10,
            "BG1 (1024,640) @ 8dB",
        );
    }

    #[test]
    fn test_soft_decoder_trait_roundtrip() {
        use crate::traits::block::BlockEncoder;
        use crate::traits::SoftDecoder;

        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let msg = gf2_core::BitVec::zeros(121);
        let cw = rm_code.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..256)
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-5.0)
                } else {
                    Llr::new(5.0)
                }
            })
            .collect();

        let decoded = rm_code.decode_soft(&llrs);
        assert_eq!(decoded.len(), 121);
        for i in 0..121 {
            assert_eq!(decoded.get(i), msg.get(i), "bit {} mismatch", i);
        }
    }
}

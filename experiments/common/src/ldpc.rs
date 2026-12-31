//! Random systematic frames shared by every arm.

use crate::{RngAlgorithm, RngIdentity};
use gf2_coding::channel::AwgnChannel;
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::{LdpcCode, LdpcEncoder};
use gf2_coding::simulation::{PointId, StreamKey, StreamScheme};
use gf2_coding::traits::block::{BlockCode, BlockEncoder};
use gf2_coding::CodeRate;
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use rand::{rngs::StdRng, SeedableRng};
use serde::{Deserialize, Serialize};
use std::ops::Range;

const SCHEME: StreamScheme = StreamScheme::new(*b"gf2ct-01");

/// Codes of the shared frame streams with fixed stream-key numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Code {
    /// DVB-T2 normal rate 1/2.
    DvbT2NormalR12 = 0,
    /// Full 5G NR BG1 mother code with lifting size 384.
    NrBg1Z384 = 1,
}

impl Code {
    /// The code families in stream-key order.
    pub const ALL: [Self; 2] = [Self::DvbT2NormalR12, Self::NrBg1Z384];

    /// Constructs the code and its standard metadata.
    pub fn build(self) -> LdpcCode {
        match self {
            Self::DvbT2NormalR12 => LdpcCode::dvb_t2_normal(CodeRate::Rate1_2),
            Self::NrBg1Z384 => LdpcCode::nr_5g(NrBaseGraph::Bg1, 384),
        }
    }
}

/// The generator behind [`Stream`].
pub fn rng_identity() -> RngIdentity {
    RngIdentity {
        algorithm: RngAlgorithm::ChaCha12,
        version: "rand 0.8 StdRng, AwgnChannel".to_owned(),
    }
}

/// The frames of one point. Arms at the same point share them, whatever their
/// Eb/N0: the location scales the noise and takes no part in the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    /// Root seed shared across decoders.
    pub seed: u64,
    /// Namespace of the sample.
    pub stage: u8,
    /// Code family.
    pub code: Code,
    /// Point index within the stage.
    pub point: u16,
}

impl Stream {
    /// The generator key of `frame`. Distinct
    /// seeds, stages, codes, points and frames have distinct keys.
    ///
    /// # Panics
    ///
    /// Panics when the frame index is at least 2³².
    pub fn key(&self, frame: u64) -> [u8; 32] {
        assert!(frame < 1 << 32);
        let index = (self.stage as u64) << 56
            | (self.code as u64) << 48
            | (self.point as u64) << 32
            | frame;
        StreamKey::new(SCHEME, self.seed, PointId::from(EbN0Db(0.0)), index).to_bytes()
    }
}

/// A transmitted word and its natural-log channel LLRs.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Systematic transmitted codeword.
    pub word: BitVec,
    /// Channel LLRs in codeword order.
    pub llrs: Vec<f32>,
}

/// One code with its encoder.
pub struct CodeFrames {
    code: LdpcCode,
    encoder: LdpcEncoder,
}

impl CodeFrames {
    /// Prepares the systematic encoder.
    ///
    /// # Panics
    ///
    /// Panics when the code has no encoder or the information bits are not the first `k` positions.
    pub fn new(code: LdpcCode) -> Self {
        let encoder = LdpcEncoder::new(code.clone()).expect("the code has an encoder");
        assert!(code
            .systematic_positions()
            .iter()
            .copied()
            .eq(0..encoder.k()));
        Self { code, encoder }
    }

    /// The code whose frames are drawn.
    pub fn code(&self) -> &LdpcCode {
        &self.code
    }

    /// The systematic encoder.
    pub fn encoder(&self) -> &LdpcEncoder {
        &self.encoder
    }

    /// Draws frame `index` of `stream` over BPSK AWGN, bit 0 sent as +1.
    ///
    /// # Panics
    ///
    /// Panics when `index` is at least 2³² or Eb/N0 yields an invalid noise variance.
    pub fn draw(&self, stream: &Stream, index: u64, ebn0_db: f64) -> Frame {
        let channel = AwgnChannel::from_eb_n0_db(EbN0Db(ebn0_db), self.encoder.rate());
        let mut rng = StdRng::from_seed(stream.key(index));
        let message = BitVec::random(self.encoder.k(), &mut rng);
        let word = self.encoder.encode(&message).expect("a k-bit message");
        let llrs = (0..word.len())
            .map(|i| {
                let symbol = if word.get(i) { -1.0 } else { 1.0 };
                (2.0 * channel.transmit(symbol, &mut rng) / channel.variance()) as f32
            })
            .collect();
        Frame { word, llrs }
    }
}

/// Checks a returned decision in a bit range, stopping at the first difference.
///
/// # Panics
///
/// Panics if a position read is outside the transmitted word.
pub fn differs(
    sent: &BitVec,
    mut range: Range<usize>,
    mut returned: impl FnMut(usize) -> bool,
) -> bool {
    range.any(|i| sent.get(i) != returned(i))
}

/// One bit per lane, with lane zero in the low bit.
pub type WaveMask = u32;

/// The error bit of one lane.
///
/// # Panics
///
/// Panics if `lane` is at least 32.
pub fn lane_error(lane: usize, error: bool) -> WaveMask {
    assert!(lane < 32);
    WaveMask::from(error) << lane
}

/// Checks that every set bit lies inside the wave.
pub fn mask_fits(mask: WaveMask, width: usize) -> bool {
    (1..=32).contains(&width) && mask.checked_shr(width as u32).unwrap_or(0) == 0
}

/// Counts frame errors in wave order.
pub fn mask_total(masks: &[WaveMask]) -> u64 {
    masks.iter().map(|mask| u64::from(mask.count_ones())).sum()
}

/// Unbiased sample variance of the error fractions. Requires valid masks and
/// a positive wave width. Returns `None` with fewer than two waves.
pub fn wave_variance(masks: &[WaveMask], width: usize) -> Option<f64> {
    let fraction = |mask: &WaveMask| f64::from(mask.count_ones()) / width as f64;
    let n = masks.len() as f64;
    let mean = masks.iter().map(fraction).sum::<f64>() / n;
    (masks.len() > 1).then(|| {
        masks
            .iter()
            .map(fraction)
            .map(|v| (v - mean).powi(2))
            .sum::<f64>()
            / (n - 1.0)
    })
}

/// Error and status masks of a full-word decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveMasks {
    /// Any wrong information bit.
    pub info: WaveMask,
    /// Any wrong codeword bit.
    pub word: WaveMask,
    /// Failed parity check.
    pub invalid: WaveMask,
    /// Native decoder failure.
    pub failed: WaveMask,
}

impl WaveMasks {
    /// Scores a full returned word with its first `k` bits systematic.
    ///
    /// # Panics
    ///
    /// Panics if `lane` is at least 32 or `k` exceeds the word length.
    pub fn score(
        &mut self,
        lane: usize,
        k: usize,
        sent: &BitVec,
        mut returned: impl FnMut(usize) -> bool,
        valid: bool,
        success: bool,
    ) {
        assert!(lane < 32 && k <= sent.len());
        let info = differs(sent, 0..k, &mut returned);
        let bit = |set| lane_error(lane, set);
        self.info |= bit(info);
        self.word |= bit(info || differs(sent, k..sent.len(), returned));
        self.invalid |= bit(!valid);
        self.failed |= bit(!success);
    }
}

//! Preset [`ModemSpec`] constructors for BPSK and Gray square-QAM, and the
//! layout check that admits a spec to the Gray-QAM backends.

use super::scalar::{DefaultScalar, ModemScalar};
use super::spec::{ModemSpec, ModemSpecParts};
use super::types::{
    BitChannelAnalysis, BitChannelSemantics, LabelWord, ModemCapabilities, Normalization,
    SymbolPoint,
};

/// Per-axis analysis entry for BPSK and QPSK, where each bit channel
/// lives on its own uncorrelated I- or Q-axis.
///
/// BPSK has one axis (I-only) and QPSK has two (one bit per axis), so
/// every bit is conditionally independent of every other bit in the
/// same symbol given the received sample under independent I/Q AWGN.
/// The LLR distribution is symmetric about zero and admits the exact
/// closed form `LLR = 4 y_axis / N0`.
const BPSK_QPSK_ANALYSIS: BitChannelAnalysis = BitChannelAnalysis {
    symmetric_llr_distribution: true,
    conditionally_independent: true,
    closed_form_llr_available: true,
};

/// Per-axis analysis entry for 16/64/256-QAM (Gray-coded square QAM).
///
/// Each axis carries `m/2` Gray-labelled PAM bits. Bits on *different*
/// axes are conditionally independent given the received sample (I and Q
/// noise are independent), but bits on the *same* axis are not: for
/// 4-PAM with Gray labels `00 → +3, 01 → +1, 11 → -1, 10 → -3`, the
/// posterior `P(b0, b1 | y)` does not generally factor as
/// `P(b0 | y) · P(b1 | y)` — equality only holds at `y = 0`. The
/// `conditionally_independent` field therefore cannot be advertised as
/// `true` for these presets. Symmetry still holds because the
/// constellation and labelling are symmetric about 0, and a
/// piecewise-linear closed-form max-log expression exists per PAM axis.
const QAM_MULTI_BIT_AXIS_ANALYSIS: BitChannelAnalysis = BitChannelAnalysis {
    symmetric_llr_distribution: true,
    conditionally_independent: false,
    closed_form_llr_available: true,
};

/// Per-bit analysis slices of the presets, one per `bits_per_symbol`.
const PRESET_ANALYSIS_M1: &[BitChannelAnalysis] = &[BPSK_QPSK_ANALYSIS; 1];
const PRESET_ANALYSIS_M2: &[BitChannelAnalysis] = &[BPSK_QPSK_ANALYSIS; 2];
const PRESET_ANALYSIS_M4: &[BitChannelAnalysis] = &[QAM_MULTI_BIT_AXIS_ANALYSIS; 4];
const PRESET_ANALYSIS_M6: &[BitChannelAnalysis] = &[QAM_MULTI_BIT_AXIS_ANALYSIS; 6];
const PRESET_ANALYSIS_M8: &[BitChannelAnalysis] = &[QAM_MULTI_BIT_AXIS_ANALYSIS; 8];

/// Returns the preset analysis slice for a given `bits_per_symbol`.
const fn preset_analysis(bits_per_symbol: u8) -> &'static [BitChannelAnalysis] {
    match bits_per_symbol {
        1 => PRESET_ANALYSIS_M1,
        2 => PRESET_ANALYSIS_M2,
        4 => PRESET_ANALYSIS_M4,
        6 => PRESET_ANALYSIS_M6,
        8 => PRESET_ANALYSIS_M8,
        _ => panic!("preset_analysis: unsupported bits_per_symbol for built-in presets"),
    }
}

/// Returns the inverse-Gray decoding of `g` over `width` bits.
///
/// Equivalent to finding `k` such that `k ^ (k >> 1) == g`.
#[cfg(test)]
#[inline]
fn inverse_gray(g: u32, width: u8) -> u32 {
    // Standard binary-reflected Gray inverse: fold in powers of two of
    // itself until all bits settle.
    let mut b = g;
    let mut shift = 1u32;
    while shift < width as u32 {
        b ^= b >> shift;
        shift *= 2;
    }
    b & ((1u32 << width) - 1)
}

/// Builds the PAM-label → signed level lookup for an `m`-bit Gray PAM.
///
/// The returned `Vec` is indexed by the raw `m`-bit PAM label (with MSB
/// corresponding to the most significant PAM bit / sign bit). The output
/// level is an odd integer in `{-(2^m - 1), -(2^m - 3), ..., +(2^m - 1)}`.
///
/// Ordering rule: position `k = 0..2^m` enumerated from the highest PAM
/// level (`+(2^m - 1)`) down to the lowest. The label at position `k` is
/// the standard binary-reflected Gray code `g(k) = k ^ (k >> 1)`, so the
/// MSB of the label is `0` on the positive side and `1` on the negative
/// side.
fn gray_pam_label_to_level(m: u8) -> Vec<i32> {
    let n = 1usize << m;
    let mut out = vec![0i32; n];
    for k in 0..n {
        // Gray code of k fits in m bits.
        let g = (k ^ (k >> 1)) as u32;
        let level = (n as i32 - 1) - 2 * (k as i32);
        out[g as usize] = level;
    }
    out
}

/// Safe square-root of `order`, returning `sqrt(order)` as a `usize`.
///
/// Panics if `order` is not a perfect square.
fn isqrt_exact(order: usize) -> usize {
    let r = (order as f64).sqrt().round() as usize;
    assert!(
        r * r == order,
        "gray_square_qam: order {order} is not a perfect square"
    );
    r
}

/// Post-normalization Gray-PAM level table of the BPSK / Gray square-QAM
/// presets, indexed by the raw Gray-PAM axis label.
///
/// BPSK (`bits_per_symbol == 1`) gives `[+1, -1]`. Gray square-QAM of
/// order `M = 2^bits_per_symbol` gives the `2^(bits_per_symbol/2)` levels
/// of the odd-integer grid scaled by `sqrt(3 / (2·(M − 1)))` for unit
/// average symbol energy.
///
/// # Panics
///
/// Panics if `bits_per_symbol` is not one of `1, 2, 4, 6, 8`.
#[doc(hidden)]
pub(crate) fn gray_pam_levels<S: ModemScalar>(bits_per_symbol: u8) -> Vec<S> {
    if bits_per_symbol == 1 {
        return vec![S::one(), -S::one()];
    }
    assert!(
        matches!(bits_per_symbol, 2 | 4 | 6 | 8),
        "gray_pam_levels: bits_per_symbol must be one of 1, 2, 4, 6, 8 (got {bits_per_symbol})"
    );
    let order = 1usize << bits_per_symbol;
    let m_half = bits_per_symbol / 2;
    let raw = gray_pam_label_to_level(m_half);
    // Scale factor for unit average symbol energy:
    //     E_raw = 2 * (M - 1) / 3
    //     scale = sqrt(3 / (2 * (M - 1)))
    let scale = (3.0_f64 / (2.0 * (order as f64 - 1.0))).sqrt();
    raw.into_iter()
        .map(|l| S::from_f64(l as f64 * scale))
        .collect()
}

/// Why an order or a [`ModemSpec`] is not one of the BPSK / Gray square-QAM
/// presets that
/// [`GrayQamMapper`](super::GrayQamMapper) and
/// [`FastGrayQamDemapper`](super::FastGrayQamDemapper) serve.
///
/// [`ReferenceMapper`](super::ReferenceMapper) and
/// [`ReferenceSoftDemapper`](super::ReferenceSoftDemapper) serve every spec.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum GrayQamSpecError {
    /// No preset has this constellation order; they have 2, 4, 16, 64 or 256.
    Order {
        /// Requested number of constellation points.
        order: usize,
    },
    /// No preset has this many bits per symbol; they have 1, 2, 4, 6 or 8.
    BitsPerSymbol {
        /// Bits per symbol of the spec.
        bits_per_symbol: u8,
    },
    /// A bit channel has other semantics than in the preset: `SingleAxisPam(0)`
    /// for BPSK, and the I-axis bits followed by the Q-axis bits for QAM.
    BitChannel {
        /// Position of the bit in the label, most significant first.
        bit: u8,
        /// Semantics of that bit in the preset.
        expected: BitChannelSemantics,
        /// Semantics the spec states.
        actual: BitChannelSemantics,
    },
    /// The capabilities leave out exact log-MAP or max-log demapping.
    DemapMethods,
    /// The BPSK labels are not stored in ascending order.
    BpskLabelOrder,
    /// The two BPSK points differ in their Q coordinate.
    BpskQuadrature {
        /// Q coordinates of the points, by index.
        q: [f64; 2],
    },
    /// A point lies off the Gray-PAM levels its label selects.
    PointOffLevel {
        /// Index of the point.
        symbol: usize,
        /// Coordinates the preset gives the label. The Q coordinate of a BPSK
        /// point is its own.
        expected: SymbolPoint<f64>,
        /// Coordinates of the point.
        actual: SymbolPoint<f64>,
    },
}

impl std::fmt::Display for GrayQamSpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not a Gray square-QAM preset: ")?;
        match self {
            Self::Order { order } => {
                write!(f, "order {order}, expected 2, 4, 16, 64 or 256")
            }
            Self::BitsPerSymbol { bits_per_symbol } => {
                write!(
                    f,
                    "{bits_per_symbol} bits per symbol, expected 1, 2, 4, 6 or 8"
                )
            }
            Self::BitChannel {
                bit,
                expected,
                actual,
            } => write!(f, "bit {bit} is {actual:?}, expected {expected:?}"),
            Self::DemapMethods => {
                f.write_str("the capabilities leave out exact log-MAP or max-log demapping")
            }
            Self::BpskLabelOrder => f.write_str("the BPSK labels are not in ascending order"),
            Self::BpskQuadrature { q: [q0, q1] } => {
                write!(f, "the BPSK points have the Q coordinates {q0} and {q1}")
            }
            Self::PointOffLevel {
                symbol,
                expected,
                actual,
            } => write!(
                f,
                "point {symbol} is ({}, {}), expected ({}, {})",
                actual.i, actual.q, expected.i, expected.q
            ),
        }
    }
}

impl std::error::Error for GrayQamSpecError {}

/// Checks `view` against the BPSK / Gray square-QAM preset layout:
/// `bits_per_symbol` in `{1, 2, 4, 6, 8}`, bit channels `SingleAxisPam(0)`
/// (BPSK) or `IAxisPam(0..m/2)` then `QAxisPam(0..m/2)` (QAM), both demap
/// methods advertised, and every point on the [`gray_pam_levels`] level of
/// its I and Q half-labels within `1e-6`. BPSK additionally stores label
/// `k` at index `k` and shares one Q coordinate between its two points.
pub(super) fn check_gray_square_qam_spec<S: ModemScalar>(
    view: &super::ModemView<'_, S>,
) -> Result<(), GrayQamSpecError> {
    let m = view.bits_per_symbol();
    if !matches!(m, 1 | 2 | 4 | 6 | 8) {
        return Err(GrayQamSpecError::BitsPerSymbol { bits_per_symbol: m });
    }
    let m_half = m / 2;
    for (bit, &actual) in (0u8..).zip(view.bit_channels()) {
        let expected = if m == 1 {
            BitChannelSemantics::SingleAxisPam(0)
        } else if bit < m_half {
            BitChannelSemantics::IAxisPam(bit)
        } else {
            BitChannelSemantics::QAxisPam(bit - m_half)
        };
        if actual != expected {
            return Err(GrayQamSpecError::BitChannel {
                bit,
                expected,
                actual,
            });
        }
    }

    let caps = view.capabilities();
    if !(caps.supports_exact_log_map && caps.supports_max_log) {
        return Err(GrayQamSpecError::DemapMethods);
    }

    if m == 1 {
        if view.label(0).bits != 0 {
            return Err(GrayQamSpecError::BpskLabelOrder);
        }
        // The fast kernel drops Q as a common additive constant.
        let q = [view.point(0).q.to_f64(), view.point(1).q.to_f64()];
        if (q[0] - q[1]).abs() >= 1e-9 {
            return Err(GrayQamSpecError::BpskQuadrature { q });
        }
    }

    // The tolerance admits `f32`-stored points (about 1e-7 absolute error
    // after `to_f64`) and rejects permuted levels.
    const LEVEL_TOL: f64 = 1e-6;
    let levels: Vec<f64> = gray_pam_levels::<f64>(m);
    let mask_half = (1u16 << m_half) - 1;
    for (symbol, label) in view.labels().iter().enumerate() {
        let p = view.point(symbol);
        let actual = SymbolPoint::new(p.i.to_f64(), p.q.to_f64());
        let expected = if m == 1 {
            SymbolPoint::new(levels[symbol], actual.q)
        } else {
            SymbolPoint::new(
                levels[usize::from((label.bits >> m_half) & mask_half)],
                levels[usize::from(label.bits & mask_half)],
            )
        };
        if (actual.i - expected.i).abs() >= LEVEL_TOL || (actual.q - expected.q).abs() >= LEVEL_TOL
        {
            return Err(GrayQamSpecError::PointOffLevel {
                symbol,
                expected,
                actual,
            });
        }
    }
    Ok(())
}

/// Core builder for a Gray-coded square-QAM preset over any [`ModemScalar`].
fn build_gray_square_qam<S: ModemScalar>(order: usize) -> Result<ModemSpec<S>, GrayQamSpecError> {
    if order == 2 {
        return Ok(build_bpsk::<S>());
    }
    if !matches!(order, 4 | 16 | 64 | 256) {
        return Err(GrayQamSpecError::Order { order });
    }

    let m_total = order.trailing_zeros() as u8; // log2(order)
    debug_assert!(m_total == 2 || m_total == 4 || m_total == 6 || m_total == 8);
    let m_half = m_total / 2;
    let sqrt_m = isqrt_exact(order); // 2^(m_total/2)

    let pam_levels: Vec<S> = gray_pam_levels::<S>(m_total);
    debug_assert_eq!(pam_levels.len(), sqrt_m);

    // Same scale as `gray_pam_levels` applies to the odd-integer grid.
    let scale_f64 = (3.0_f64 / (2.0 * (order as f64 - 1.0))).sqrt();
    let scale = S::from_f64(scale_f64);

    let n = 1usize << m_total;
    let mut points = Vec::with_capacity(n);
    let mut labels = Vec::with_capacity(n);
    let mask_half = (1u16 << m_half) - 1;

    for v in 0..n {
        let i_label = ((v >> m_half) as u16) & mask_half;
        let q_label = (v as u16) & mask_half;
        let i_f = pam_levels[i_label as usize];
        let q_f = pam_levels[q_label as usize];
        points.push(SymbolPoint::new(i_f, q_f));
        labels.push(LabelWord::new(v as u16, m_total));
    }

    let mut bit_channels = Vec::with_capacity(m_total as usize);
    for k in 0..m_half {
        bit_channels.push(BitChannelSemantics::IAxisPam(k));
    }
    for k in 0..m_half {
        bit_channels.push(BitChannelSemantics::QAxisPam(k));
    }

    let parts = ModemSpecParts {
        points,
        labels,
        bits_per_symbol: m_total,
        bit_channels,
        normalization: Normalization::UnitAverageSymbolEnergy,
        normalization_scale: scale,
        capabilities: ModemCapabilities {
            supports_exact_log_map: true,
            supports_max_log: true,
            analysis: preset_analysis(m_total),
        },
    };
    Ok(ModemSpec::from_parts_checked(parts))
}

/// Core builder for the BPSK preset over any [`ModemScalar`].
fn build_bpsk<S: ModemScalar>() -> ModemSpec<S> {
    let one = S::one();
    let zero = S::zero();
    let points = vec![SymbolPoint::new(one, zero), SymbolPoint::new(-one, zero)];
    let labels = vec![LabelWord::new(0, 1), LabelWord::new(1, 1)];
    let bit_channels = vec![BitChannelSemantics::SingleAxisPam(0)];

    let parts = ModemSpecParts {
        points,
        labels,
        bits_per_symbol: 1,
        bit_channels,
        normalization: Normalization::UnitAverageSymbolEnergy,
        normalization_scale: one,
        capabilities: ModemCapabilities {
            supports_exact_log_map: true,
            supports_max_log: true,
            analysis: preset_analysis(1),
        },
    };
    ModemSpec::from_parts_checked(parts)
}

impl ModemSpec<DefaultScalar> {
    /// BPSK preset: `±1` on the I axis with unit symbol energy.
    ///
    /// Label mapping: bit `0` → `+1`, bit `1` → `-1`. The single bit
    /// position carries [`BitChannelSemantics::SingleAxisPam`]`(0)`.
    pub fn bpsk() -> Self {
        build_bpsk::<DefaultScalar>()
    }

    /// Gray-coded square-QAM preset, stored post-normalized to unit average
    /// symbol energy.
    ///
    /// For `order >= 4` the first `m/2` MSBs of a label form the I-axis
    /// Gray-PAM label (MSB = coarsest level) and the remaining `m/2` bits
    /// the Q-axis label. `order = 2` is [`ModemSpec::bpsk`]. On each axis
    /// the binary-reflected Gray label of `k` selects the `k`-th level
    /// counted from the most positive.
    ///
    /// # Errors
    ///
    /// Returns [`GrayQamSpecError::Order`] if `order` is not one of
    /// `2, 4, 16, 64, 256`.
    pub fn gray_square_qam(order: usize) -> Result<Self, GrayQamSpecError> {
        build_gray_square_qam::<DefaultScalar>(order)
    }
}

impl<S: ModemScalar> ModemSpec<S> {
    /// Scalar-generic companion of [`ModemSpec::bpsk`].
    pub fn bpsk_with_scalar() -> Self {
        build_bpsk::<S>()
    }

    /// Scalar-generic companion of [`ModemSpec::gray_square_qam`].
    ///
    /// # Errors
    ///
    /// Returns [`GrayQamSpecError::Order`] if `order` is not one of
    /// `2, 4, 16, 64, 256`.
    pub fn gray_square_qam_with_scalar(order: usize) -> Result<Self, GrayQamSpecError> {
        build_gray_square_qam::<S>(order)
    }
}

#[cfg(test)]
mod tests {
    use super::super::DefaultScalar;
    use super::*;

    fn all_orders() -> [usize; 5] {
        [2, 4, 16, 64, 256]
    }

    #[test]
    fn test_inverse_gray_roundtrip() {
        for width in 1u8..=8 {
            for k in 0u32..(1 << width) {
                let g = k ^ (k >> 1);
                assert_eq!(inverse_gray(g, width), k, "width={width}, k={k}");
            }
        }
    }

    #[test]
    fn test_gray_pam_levels_adjacent_differ_by_one_bit() {
        for m in 1u8..=4 {
            let lut = gray_pam_label_to_level(m);
            let mut pairs: Vec<(i32, u16)> = lut
                .iter()
                .enumerate()
                .map(|(lbl, &lvl)| (lvl, lbl as u16))
                .collect();
            pairs.sort_by_key(|p| p.0);
            for w in pairs.windows(2) {
                let d = (w[0].1 ^ w[1].1).count_ones();
                assert_eq!(d, 1, "Gray adjacency broken at m={m}, pair={w:?}");
            }
        }
    }

    #[test]
    fn test_preset_bpsk_basic() {
        let spec = ModemSpec::bpsk();
        assert_eq!(spec.num_symbols(), 2);
        assert_eq!(spec.bits_per_symbol(), 1);
        let v = spec.view();
        assert_eq!(v.point(0), SymbolPoint::<DefaultScalar>::new(1.0, 0.0));
        assert_eq!(v.point(1), SymbolPoint::<DefaultScalar>::new(-1.0, 0.0));
        assert_eq!(v.bit_channel(0), BitChannelSemantics::SingleAxisPam(0));
    }

    #[test]
    fn test_preset_gray_square_qam_counts() {
        for order in all_orders() {
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            assert_eq!(spec.num_symbols(), order, "num_symbols for order {order}");
            let m = order.trailing_zeros() as u8;
            assert_eq!(
                spec.bits_per_symbol(),
                m,
                "bits_per_symbol for order {order}"
            );
            assert!(spec.capabilities().supports_exact_log_map);
            assert!(spec.capabilities().supports_max_log);
        }
    }

    #[test]
    fn test_preset_labels_are_bijection() {
        for order in all_orders() {
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let m = spec.bits_per_symbol();
            let mut seen = vec![false; order];
            for l in spec.view().labels() {
                assert_eq!(l.width, m);
                assert!(!seen[l.bits as usize]);
                seen[l.bits as usize] = true;
            }
            assert!(seen.iter().all(|b| *b));
        }
    }

    #[test]
    fn test_preset_unit_average_symbol_energy_f32() {
        for order in all_orders() {
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let mut acc = 0.0_f64;
            for p in spec.view().points() {
                acc += (p.i as f64).powi(2) + (p.q as f64).powi(2);
            }
            let mean = acc / order as f64;
            assert!(
                (mean - 1.0).abs() < 1e-5,
                "order {order} f32 mean energy = {mean}"
            );
        }
    }

    #[test]
    fn test_preset_unit_average_symbol_energy_f64() {
        for order in all_orders() {
            let spec: ModemSpec<f64> =
                ModemSpec::<f64>::gray_square_qam_with_scalar(order).unwrap();
            let mut acc = 0.0_f64;
            for p in spec.view().points() {
                acc += p.i * p.i + p.q * p.q;
            }
            let mean = acc / order as f64;
            assert!(
                (mean - 1.0).abs() < 1e-10,
                "order {order} f64 mean energy = {mean}"
            );
        }
    }

    #[test]
    fn test_preset_gray_axis_adjacency() {
        for order in [4usize, 16, 64, 256] {
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let m = spec.bits_per_symbol();
            let m_half = m / 2;
            let mask_half = (1u16 << m_half) - 1;
            let sqrt_m = 1usize << m_half;

            for q_label in 0u16..sqrt_m as u16 {
                let mut row: Vec<(f64, u16)> = Vec::with_capacity(sqrt_m);
                for (idx, l) in spec.view().labels().iter().enumerate() {
                    if (l.bits & mask_half) == q_label {
                        let i_bits = (l.bits >> m_half) & mask_half;
                        row.push((spec.view().point(idx).i as f64, i_bits));
                    }
                }
                row.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                for w in row.windows(2) {
                    let d = (w[0].1 ^ w[1].1).count_ones();
                    assert_eq!(
                        d, 1,
                        "I-axis Gray adjacency broken for order {order}, q_label {q_label}: {w:?}"
                    );
                }
            }
            for i_label in 0u16..sqrt_m as u16 {
                let mut col: Vec<(f64, u16)> = Vec::with_capacity(sqrt_m);
                for (idx, l) in spec.view().labels().iter().enumerate() {
                    if ((l.bits >> m_half) & mask_half) == i_label {
                        let q_bits = l.bits & mask_half;
                        col.push((spec.view().point(idx).q as f64, q_bits));
                    }
                }
                col.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                for w in col.windows(2) {
                    let d = (w[0].1 ^ w[1].1).count_ones();
                    assert_eq!(
                        d, 1,
                        "Q-axis Gray adjacency broken for order {order}, i_label {i_label}: {w:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_preset_qpsk_matches_label_layout() {
        let spec = ModemSpec::gray_square_qam(4).unwrap();
        let delta = (0.5_f64).sqrt();
        // Label layout (MSB = I-bit, LSB = Q-bit):
        //   bit I = 0 -> I = +delta;  bit I = 1 -> I = -delta
        //   bit Q = 0 -> Q = +delta;  bit Q = 1 -> Q = -delta
        let expected = [
            (0b00_u16, delta, delta),
            (0b01_u16, delta, -delta),
            (0b10_u16, -delta, delta),
            (0b11_u16, -delta, -delta),
        ];
        for (label_bits, want_i, want_q) in expected {
            let idx = spec
                .view()
                .labels()
                .iter()
                .position(|l| l.bits == label_bits)
                .expect("label present");
            let p = spec.view().point(idx);
            assert!(
                (p.i as f64 - want_i).abs() < 1e-6,
                "I mismatch for label {label_bits:02b}: got {}, want {}",
                p.i,
                want_i
            );
            assert!(
                (p.q as f64 - want_q).abs() < 1e-6,
                "Q mismatch for label {label_bits:02b}: got {}, want {}",
                p.q,
                want_q
            );
        }
    }

    #[test]
    fn test_preset_bit_channel_semantics_layout() {
        let spec = ModemSpec::gray_square_qam(16).unwrap();
        let bc = spec.view().bit_channels();
        assert_eq!(bc[0], BitChannelSemantics::IAxisPam(0));
        assert_eq!(bc[1], BitChannelSemantics::IAxisPam(1));
        assert_eq!(bc[2], BitChannelSemantics::QAxisPam(0));
        assert_eq!(bc[3], BitChannelSemantics::QAxisPam(1));
    }

    #[test]
    fn an_order_without_a_preset_is_an_error() {
        for order in [0, 1, 8, 32, 1024, usize::MAX] {
            let expected = GrayQamSpecError::Order { order };
            assert_eq!(
                ModemSpec::gray_square_qam(order).err(),
                Some(expected.clone())
            );
            assert_eq!(
                ModemSpec::<f64>::gray_square_qam_with_scalar(order).err(),
                Some(expected.clone())
            );
            assert!(expected.to_string().contains(&format!("order {order},")));
        }
    }

    #[test]
    fn test_preset_bpsk_bit_channel_analysis() {
        let spec = ModemSpec::bpsk();
        let caps = spec.capabilities();
        assert_eq!(caps.analysis.len(), spec.bits_per_symbol() as usize);
        for a in caps.analysis {
            assert!(a.symmetric_llr_distribution);
            assert!(a.conditionally_independent);
            assert!(a.closed_form_llr_available);
        }
    }

    #[test]
    fn test_preset_qpsk_bit_channel_analysis_all_flags_true() {
        // QPSK places exactly one bit per axis, so each bit is
        // conditionally independent of every other bit in the symbol.
        let spec = ModemSpec::gray_square_qam(4).unwrap();
        let caps = spec.capabilities();
        assert_eq!(caps.analysis.len(), 2);
        for (k, a) in caps.analysis.iter().enumerate() {
            assert!(a.symmetric_llr_distribution, "QPSK bit {k}");
            assert!(a.conditionally_independent, "QPSK bit {k}");
            assert!(a.closed_form_llr_available, "QPSK bit {k}");
        }
    }

    #[test]
    fn test_preset_gray_square_qam_multi_bit_axis_not_conditionally_independent() {
        // 16/64/256-QAM carry multiple Gray-PAM bits per axis. Bits on
        // different axes are conditionally independent, but bits on the
        // same axis are not in general (P(b0,b1|y) != P(b0|y)P(b1|y)
        // except at y=0), so the flag must be advertised as `false`.
        // Symmetry and closed-form availability still hold.
        for order in [16usize, 64, 256] {
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let caps = spec.capabilities();
            assert_eq!(
                caps.analysis.len(),
                spec.bits_per_symbol() as usize,
                "analysis len mismatch for order {order}"
            );
            for (k, a) in caps.analysis.iter().enumerate() {
                assert!(
                    a.symmetric_llr_distribution,
                    "order {order} bit {k} symmetric"
                );
                assert!(
                    !a.conditionally_independent,
                    "order {order} bit {k} must not claim conditional independence"
                );
                assert!(
                    a.closed_form_llr_available,
                    "order {order} bit {k} closed_form"
                );
            }
        }
    }
}

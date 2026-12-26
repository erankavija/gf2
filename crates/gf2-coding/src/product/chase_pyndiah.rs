//! Chase-Pyndiah soft-input soft-output (SISO) decoder for turbo product codes
//! (`@/citation/Chase1972`, `@/citation/Pyndiah1998`).

use crate::llr::{Llr, ReliabilityPermutation};
use crate::traits::{DecoderResult, SoftDecoder};
use crate::CodeError;
use gf2_core::{BitMatrix, BitVec};

use super::{ProductCode, ProductComponent, TurboDecoderResult};

/// Largest `p` whose `2^p` candidate codewords a `Vec` can address.
const MAX_CANDIDATE_BITS: usize =
    (isize::MAX as usize / std::mem::size_of::<Vec<bool>>()).ilog2() as usize;

/// Configuration for the Chase-Pyndiah turbo product code decoder.
#[derive(Clone, Debug)]
pub struct ChasePyndiahConfig {
    /// Maximum number of row-column iteration pairs.
    pub max_iterations: usize,

    /// Number of least reliable positions to flip in the Chase search.
    ///
    /// The search generates and holds 2^p candidate codewords per component
    /// decode. A `p` above the component code length acts as that length.
    /// [`ChasePyndiahDecoder::with_config`] then refuses more than 58
    /// positions on a 64-bit target: a `Vec` cannot address their candidates.
    pub p: usize,

    /// Per-half-iteration extrinsic scaling schedule.
    ///
    /// `alpha[h]` scales the extrinsic LLRs at half-iteration `h`.
    /// Half-iteration 0 is the first row step, 1 is the first column step,
    /// 2 is the second row step, etc.
    ///
    /// If the schedule is shorter than the total number of half-iterations,
    /// its last entry repeats.
    pub alpha: Vec<f32>,

    /// Per-half-iteration extrinsic bound schedule.
    ///
    /// The extrinsic at half-iteration `h` is clamped to
    /// `beta[h] * mean_j |L_j|`.  A schedule shorter than the total number of
    /// half-iterations repeats its last entry.
    pub beta: Vec<f32>,
}

impl Default for ChasePyndiahConfig {
    fn default() -> Self {
        Self {
            max_iterations: 8,
            p: 4,
            alpha: vec![0.0, 0.2, 0.3, 0.5, 0.7, 0.9, 1.0, 1.0],
            beta: vec![0.2, 0.4, 0.6, 0.8, 1.0, 1.2, 1.2, 1.2],
        }
    }
}

/// Why a [`ChasePyndiahDecoder`] cannot be built.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChasePyndiahError {
    /// The component code has no parity-check matrix, or one with more than 32
    /// rows.
    Component(CodeError),
    /// The Chase search would hold more candidates than a `Vec` can address.
    TooManyPositions {
        /// Requested [`ChasePyndiahConfig::p`].
        p: usize,
        /// Largest supported number of positions.
        limit: usize,
    },
}

impl std::fmt::Display for ChasePyndiahError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Component(error) => write!(f, "component code: {error}"),
            Self::TooManyPositions { p, limit } => {
                write!(f, "Chase search depth p = {p} exceeds the limit {limit}")
            }
        }
    }
}

impl std::error::Error for ChasePyndiahError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Component(error) => Some(error),
            Self::TooManyPositions { .. } => None,
        }
    }
}

impl From<CodeError> for ChasePyndiahError {
    fn from(error: CodeError) -> Self {
        Self::Component(error)
    }
}

/// Chase-Pyndiah turbo product code decoder.
///
/// The turbo loop alternates between row-wise and column-wise SISO decodes,
/// exchanging extrinsic information under the per-half-iteration alpha/beta
/// schedules.
pub struct ChasePyndiahDecoder<C: ProductComponent> {
    component: C,
    config: ChasePyndiahConfig,
    /// Component codeword length.
    n: usize,
    /// Component message length.
    k: usize,
    /// `h_cols[j]` is a bitmask where bit `r` is set if H[r][j] == 1.
    h_cols: Vec<u32>,
    product_code: ProductCode<C>,
}

impl<C: ProductComponent> std::fmt::Debug for ChasePyndiahDecoder<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChasePyndiahDecoder")
            .field("n", &self.n)
            .field("k", &self.k)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<C: ProductComponent + Clone> SoftDecoder for ChasePyndiahDecoder<C> {
    /// Message bits of the product code, the square of the component's.
    fn k(&self) -> usize {
        self.product_code.k()
    }

    /// Codeword bits of the product code, the square of the component's.
    fn n(&self) -> usize {
        self.product_code.n()
    }

    /// Returns the message bits of [`Self::decode`].
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode`] does.
    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode(llrs).decoded_bits
    }

    /// Reports the decode of [`Self::decode`]. `converged` and
    /// `syndrome_check_passed` state whether the final hard decisions form a
    /// product codeword, also when the iterations ran out.
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode`] does.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        let (result, hard) = self.run(llrs);
        self.product_code.soft_result(result, hard)
    }
}

impl<C: ProductComponent + Clone> ChasePyndiahDecoder<C> {
    /// Creates a Chase-Pyndiah decoder with the default
    /// [`ChasePyndiahConfig`].
    ///
    /// # Errors
    ///
    /// As [`Self::with_config`].
    pub fn new(component: C) -> Result<Self, ChasePyndiahError> {
        Self::with_config(component, ChasePyndiahConfig::default())
    }

    /// Creates a Chase-Pyndiah decoder for the given component code.
    ///
    /// # Errors
    ///
    /// Returns [`ChasePyndiahError::Component`] with
    /// [`CodeError::TooManyParityChecks`] if the parity-check matrix has more
    /// than 32 rows, since syndrome bitmasks are stored as `u32`, or with the
    /// component's error if it has no parity-check matrix. Returns
    /// [`ChasePyndiahError::TooManyPositions`] if `config.p` exceeds the limit
    /// [`ChasePyndiahConfig::p`] states.
    pub fn with_config(
        component: C,
        config: ChasePyndiahConfig,
    ) -> Result<Self, ChasePyndiahError> {
        let n = component.n();
        let k = component.k();
        let h = component.parity_check_matrix()?;
        let n_checks = h.rows();
        let limit = u32::BITS as usize;
        if n_checks > limit {
            return Err(CodeError::TooManyParityChecks {
                checks: n_checks,
                limit,
            }
            .into());
        }

        if config.p.min(n) > MAX_CANDIDATE_BITS {
            return Err(ChasePyndiahError::TooManyPositions {
                p: config.p,
                limit: MAX_CANDIDATE_BITS,
            });
        }

        let h_cols: Vec<u32> = (0..n)
            .map(|j| {
                let mut mask = 0u32;
                for r in 0..n_checks {
                    if h.get(r, j) {
                        mask |= 1u32 << r;
                    }
                }
                mask
            })
            .collect();

        let product_code = ProductCode::new(component.clone());
        Ok(Self {
            component,
            config,
            n,
            k,
            h_cols,
            product_code,
        })
    }

    /// Decodes a received product codeword from `n^2` row-major channel LLRs,
    /// where a positive LLR favours bit 0.
    ///
    /// Decoding stops early when the hard-decision matrix forms a valid
    /// product codeword.
    ///
    /// # Panics
    ///
    /// Panics if `channel_llrs.len() != n^2`.
    /// Panics if any LLR has a NaN magnitude and at least one iteration runs.
    /// Panics if `alpha` or `beta` is empty and at least one iteration runs.
    ///
    /// # Complexity
    ///
    /// O(I × n² × 2^p) for I iteration pairs, plus the component re-encodes
    /// and one product-codeword check per half-iteration.
    pub fn decode(&self, channel_llrs: &[Llr]) -> TurboDecoderResult {
        self.run(channel_llrs).0
    }

    /// Decodes, and returns the final hard decisions with a result that no
    /// accepted codeword ended.
    fn run(&self, channel_llrs: &[Llr]) -> (TurboDecoderResult, Option<BitMatrix>) {
        let n = self.n;
        let n_sq = n * n;
        assert_eq!(
            channel_llrs.len(),
            n_sq,
            "Channel LLR length {} must equal n^2 = {}",
            channel_llrs.len(),
            n_sq
        );

        let l_ch: Vec<Vec<f32>> = (0..n)
            .map(|i| (0..n).map(|j| channel_llrs[i * n + j].value()).collect())
            .collect();

        let mut l_a: Vec<Vec<f32>> = vec![vec![0.0; n]; n];

        let mut half_iter: usize = 0;

        for iteration in 0..self.config.max_iterations {
            let alpha_h = self.config.alpha[half_iter.min(self.config.alpha.len() - 1)];
            let beta_h = self.config.beta[half_iter.min(self.config.beta.len() - 1)];

            let mut l_e: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
            for i in 0..n {
                let input: Vec<f32> = (0..n).map(|j| l_ch[i][j] + l_a[i][j]).collect();
                let w = self.chase_pyndiah_siso(&input, beta_h);
                for j in 0..n {
                    l_e[i][j] = w[j] - input[j];
                }
            }

            let l_total_row: Vec<Vec<f32>> = (0..n)
                .map(|i| (0..n).map(|j| l_ch[i][j] + l_a[i][j] + l_e[i][j]).collect())
                .collect();
            let hard = self.product_code.hard_decisions(&l_total_row);
            if self.product_code.is_valid_codeword(&hard) {
                let result = TurboDecoderResult {
                    decoded_bits: self.product_code.extract_message(&hard),
                    iterations: iteration + 1,
                    converged: true,
                    total_queries: None,
                    queries_per_bit: None,
                };
                return (result, None);
            }

            for i in 0..n {
                for j in 0..n {
                    l_a[i][j] = alpha_h * l_e[i][j];
                }
            }

            half_iter += 1;

            let alpha_h = self.config.alpha[half_iter.min(self.config.alpha.len() - 1)];
            let beta_h = self.config.beta[half_iter.min(self.config.beta.len() - 1)];

            let mut l_e: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
            for j in 0..n {
                let input: Vec<f32> = (0..n).map(|i| l_ch[i][j] + l_a[i][j]).collect();
                let w = self.chase_pyndiah_siso(&input, beta_h);
                for i in 0..n {
                    l_e[i][j] = w[i] - input[i];
                }
            }

            let l_total_col: Vec<Vec<f32>> = (0..n)
                .map(|i| (0..n).map(|j| l_ch[i][j] + l_a[i][j] + l_e[i][j]).collect())
                .collect();
            let hard = self.product_code.hard_decisions(&l_total_col);
            if self.product_code.is_valid_codeword(&hard) {
                let result = TurboDecoderResult {
                    decoded_bits: self.product_code.extract_message(&hard),
                    iterations: iteration + 1,
                    converged: true,
                    total_queries: None,
                    queries_per_bit: None,
                };
                return (result, None);
            }

            for i in 0..n {
                for j in 0..n {
                    l_a[i][j] = alpha_h * l_e[i][j];
                }
            }

            half_iter += 1;
        }

        let final_llrs: Vec<Vec<f32>> = (0..n)
            .map(|i| (0..n).map(|j| l_ch[i][j] + l_a[i][j]).collect())
            .collect();
        let hard = self.product_code.hard_decisions(&final_llrs);

        let result = TurboDecoderResult {
            decoded_bits: self.product_code.extract_message(&hard),
            iterations: self.config.max_iterations,
            converged: false,
            total_queries: None,
            queries_per_bit: None,
        };
        (result, Some(hard))
    }

    /// Performs one Chase-Pyndiah SISO decode on a single row or column and
    /// returns the soft output `W` for the combined channel + a-priori LLRs
    /// `input`.
    ///
    /// # Complexity
    ///
    /// O(2^p * n) plus the component re-encodes.
    fn chase_pyndiah_siso(&self, input: &[f32], beta: f32) -> Vec<f32> {
        let n = self.n;
        let k = self.k;
        let p = self.config.p.min(n);

        let hard: Vec<bool> = input
            .iter()
            .copied()
            .map(Llr::new)
            .map(Llr::hard_decision)
            .collect();
        let reliability: Vec<f32> = input.iter().copied().map(f32::abs).collect();

        let least_reliable: Vec<usize> = ReliabilityPermutation::from_magnitudes(&reliability)
            .ascending()
            .iter()
            .take(p)
            .copied()
            .collect();

        let mean_reliability: f32 = reliability.iter().copied().sum::<f32>() / n as f32;

        let num_patterns = 1usize << p;
        let mut codewords: Vec<Vec<bool>> = Vec::with_capacity(num_patterns);
        let mut correlations: Vec<f32> = Vec::with_capacity(num_patterns);

        for pattern in 0..num_patterns {
            let mut candidate: Vec<bool> = hard.clone();
            for (bit_idx, &pos) in least_reliable.iter().enumerate() {
                if pattern & (1 << bit_idx) != 0 {
                    candidate[pos] = !candidate[pos];
                }
            }

            let syndrome = self.compute_syndrome(&candidate);
            if syndrome != 0 {
                if let Some(j) = (0..n).find(|&j| self.h_cols[j] == syndrome) {
                    candidate[j] = !candidate[j];
                } else {
                    let mut msg = BitVec::with_capacity(k);
                    for &bit in candidate.iter().take(k) {
                        msg.push_bit(bit);
                    }
                    let encoded = self.component.encode(&msg).unwrap();
                    candidate = (0..n).map(|j| encoded.get(j)).collect();
                }
            }

            // M = sum_j L_j * (1 - 2*bit_j)
            let corr: f32 = (0..n)
                .map(|j| {
                    let bipolar = if candidate[j] { -1.0f32 } else { 1.0 };
                    input[j] * bipolar
                })
                .sum();
            codewords.push(candidate);
            correlations.push(corr);
        }

        let (ml_idx, &ml_corr) = correlations
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap())
            .unwrap();
        let ml_codeword = &codewords[ml_idx];

        // The raw W_j = c_d_j * (M_ML - M_comp_j) / 2 is unbounded in the LLR
        // domain when the competitor is far from ML, so the extrinsic
        // (W - input) is bounded by the beta schedule times the mean
        // reliability.
        let ext_bound = beta * mean_reliability;

        let mut w = vec![0.0f32; n];
        for i in 0..n {
            let ml_bipolar = if ml_codeword[i] { -1.0f32 } else { 1.0 };

            let mut best_comp_corr: Option<f32> = None;
            for (idx, corr) in correlations.iter().enumerate() {
                if idx == ml_idx {
                    continue;
                }
                if codewords[idx][i] != ml_codeword[i] {
                    best_comp_corr = Some(match best_comp_corr {
                        None => *corr,
                        Some(prev) => prev.max(*corr),
                    });
                }
            }

            let raw_w = match best_comp_corr {
                Some(comp_corr) => ml_bipolar * (ml_corr - comp_corr) / 2.0,
                // No competitor: zero extrinsic.
                None => input[i],
            };

            let ext = (raw_w - input[i]).clamp(-ext_bound, ext_bound);
            w[i] = input[i] + ext;
        }

        w
    }

    /// Returns the syndrome of `candidate` as a bitmask: the XOR of
    /// `h_cols[j]` over its set bits `j`.
    fn compute_syndrome(&self, candidate: &[bool]) -> u32 {
        let mut syndrome = 0u32;
        for (j, &bit) in candidate.iter().enumerate() {
            if bit {
                syndrome ^= self.h_cols[j];
            }
        }
        syndrome
    }

    /// Returns a reference to the decoder configuration.
    pub fn config(&self) -> &ChasePyndiahConfig {
        &self.config
    }

    /// Returns a reference to the component code.
    pub fn component(&self) -> &C {
        &self.component
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::ExtendedBchComponent;
    use crate::traits::block::BlockEncoder;

    #[test]
    fn test_config_default() {
        let config = ChasePyndiahConfig::default();
        assert_eq!(config.max_iterations, 8);
        assert_eq!(config.p, 4);
        assert_eq!(config.alpha.len(), 8);
        assert_eq!(config.beta.len(), 8);
        assert!((config.alpha[0] - 0.0).abs() < 1e-10);
        assert!((config.alpha[1] - 0.2).abs() < 1e-10);
        assert!((config.alpha[7] - 1.0).abs() < 1e-10);
        assert!((config.beta[0] - 0.2).abs() < 1e-10);
        assert!((config.beta[7] - 1.2).abs() < 1e-10);
    }

    #[test]
    fn a_component_with_more_than_32_checks_is_refused() {
        let component = crate::drm::DrmCode::new(6, 31);
        assert_eq!(
            ChasePyndiahDecoder::new(component).err(),
            Some(ChasePyndiahError::Component(
                CodeError::TooManyParityChecks {
                    checks: 33,
                    limit: 32
                }
            ))
        );
    }

    /// The storage of the `2^p` candidates bounds the positions of a long code.
    #[test]
    fn a_search_depth_above_the_limit_is_refused() {
        let build = |component, p| {
            let config = ChasePyndiahConfig {
                p,
                ..ChasePyndiahConfig::default()
            };
            ChasePyndiahDecoder::with_config(component, config).err()
        };
        let limit = MAX_CANDIDATE_BITS;
        assert_eq!(build(ExtendedBchComponent::ebch_64_57(), limit), None);
        for p in [limit + 1, 64, usize::MAX] {
            assert_eq!(
                build(ExtendedBchComponent::ebch_64_57(), p),
                Some(ChasePyndiahError::TooManyPositions { p, limit })
            );
        }
    }

    /// The [4, 3] single-parity code, shorter than the depths below.
    #[test]
    fn a_search_depth_above_the_code_length_acts_as_the_length() {
        let decode = |p| {
            let config = ChasePyndiahConfig {
                p,
                ..ChasePyndiahConfig::default()
            };
            ChasePyndiahDecoder::with_config(crate::drm::DrmCode::new(2, 3), config)
                .expect("a short code serves every depth")
                .chase_pyndiah_siso(&[0.9, -0.2, 1.4, 0.7], 1.0)
        };
        let at_length = decode(4);
        for p in [5, 64, usize::MAX] {
            assert_eq!(decode(p), at_length);
        }
    }

    #[test]
    #[should_panic(expected = "reliability magnitude cannot be NaN")]
    fn test_siso_uses_canonical_reliability_input_contract() {
        let component = ExtendedBchComponent::ebch_16_11();
        let decoder = ChasePyndiahDecoder::new(component).unwrap();

        let mut input = vec![1.0; 16];
        input[0] = f32::NAN;
        let _ = decoder.chase_pyndiah_siso(&input, 0.5);
    }

    #[test]
    fn test_extract_message_uses_canonical_hard_decision_for_signed_zero_and_infinity() {
        let component = ExtendedBchComponent::ebch_16_11();
        let decoder = ChasePyndiahDecoder::new(component).unwrap();

        let mut matrix = vec![vec![f32::INFINITY; 16]; 16];
        matrix[0][0] = -0.0;
        matrix[0][1] = f32::NEG_INFINITY;

        let code = &decoder.product_code;
        let decoded = code.extract_message(&code.hard_decisions(&matrix));
        assert!(!decoded.get(0), "signed zero must map to bit zero");
        assert!(decoded.get(1), "negative infinity must map to bit one");
    }

    #[test]
    fn test_syndrome_check_valid_codeword() {
        let component = ExtendedBchComponent::ebch_16_11();
        let decoder = ChasePyndiahDecoder::new(component.clone()).unwrap();

        let mut msg = BitVec::with_capacity(11);
        for i in 0..11 {
            msg.push_bit(i % 3 == 0);
        }
        let codeword = component.encode(&msg).unwrap();
        let candidate: Vec<bool> = (0..16).map(|j| codeword.get(j)).collect();

        let syndrome = decoder.compute_syndrome(&candidate);
        assert_eq!(
            syndrome, 0,
            "Valid codeword must have zero syndrome, got {syndrome:#010b}"
        );

        let mut corrupted = candidate.clone();
        corrupted[0] = !corrupted[0];
        let syndrome = decoder.compute_syndrome(&corrupted);
        assert_ne!(syndrome, 0, "Corrupted codeword must have nonzero syndrome");
    }

    #[test]
    fn test_chase_search_noiseless() {
        let component = ExtendedBchComponent::ebch_16_11();
        let decoder = ChasePyndiahDecoder::with_config(
            component.clone(),
            ChasePyndiahConfig {
                p: 3,
                ..ChasePyndiahConfig::default()
            },
        )
        .unwrap();

        let input: Vec<f32> = vec![10.0; 16];
        let w = decoder.chase_pyndiah_siso(&input, 0.5);

        for (i, &wi) in w.iter().enumerate() {
            assert!(
                wi > 0.0,
                "Soft output W[{i}] = {wi} should be positive for all-zeros input"
            );
        }
    }

    #[test]
    fn test_decode_all_zeros_high_snr() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = ChasePyndiahConfig {
            max_iterations: 4,
            p: 3,
            ..ChasePyndiahConfig::default()
        };
        let decoder = ChasePyndiahDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(8.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(result.converged, "Should converge at high SNR");
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(
            result.decoded_bits.count_ones(),
            0,
            "Decoded message should be all-zeros"
        );
    }

    /// Component and turbo decodes over dRM(32, 21).
    #[test]
    fn drm_32_21_components_and_products_decode() {
        let component = crate::drm::DrmCode::drm_32_21();
        let config = |max_iterations| ChasePyndiahConfig {
            max_iterations,
            p: 4,
            ..ChasePyndiahConfig::default()
        };
        let decoder = ChasePyndiahDecoder::with_config(component.clone(), config(8)).unwrap();

        let mut message = BitVec::zeros(21);
        (0..21).step_by(2).for_each(|i| message.set(i, true));
        for word in [BitVec::zeros(32), component.encode(&message).unwrap()] {
            let candidate: Vec<bool> = (0..32).map(|j| word.get(j)).collect();
            assert_eq!(decoder.compute_syndrome(&candidate), 0);
            let input: Vec<f32> = candidate
                .iter()
                .map(|&bit| if bit { -10.0 } else { 10.0 })
                .collect();
            let output = decoder.chase_pyndiah_siso(&input, 0.5);
            assert!(output.iter().zip(&input).all(|(w, x)| w * x > 0.0));
        }

        let once = ChasePyndiahDecoder::with_config(component.clone(), config(1)).unwrap();
        assert!(once.decode(&[Llr::new(4.0); 1024]).converged);

        let mut scattered = vec![Llr::new(3.0); 1024];
        for position in [5, 37, 100, 200, 350, 500, 700, 850] {
            scattered[position] = Llr::new(-1.0);
        }
        let result = decoder.decode(&scattered);
        assert!(result.converged);
        assert_eq!(result.decoded_bits.count_ones(), 0);

        let product = ProductCode::new(component);
        let mut message = BitVec::zeros(21 * 21);
        (0..21 * 21).step_by(3).for_each(|i| message.set(i, true));
        let codeword = product.encode(&message).unwrap();
        let llrs: Vec<Llr> = (0..1024)
            .map(|i| Llr::new(if codeword.get(i) { -8.0 } else { 8.0 }))
            .collect();
        assert_eq!(decoder.decode(&llrs).decoded_bits, message);
    }
}

//! BCJR (forward-backward) SISO decoder for linear block codes
//! (`@/citation/Bahl1974`) on the syndrome trellis (`@/citation/Wolf1978`,
//! `@/citation/McEliece1996`), in the log-MAP formulation.

use crate::grand::SisoResult;
use crate::llr::Llr;
use crate::CodeError;
use gf2_core::BitMatrix;

/// Rows of H beyond which the `2^m`-state trellis is infeasible.
const MAX_PARITY_CHECKS: usize = 20;

/// BCJR SISO decoder on the syndrome trellis of a parity-check matrix H: the
/// state at boundary `i` is the partial syndrome of bits `0..i`, and bit `i`
/// set XORs column `i` of H into it.
#[derive(Clone)]
pub struct BcjrDecoder {
    /// Column bitmasks of H: h_cols[i] is the i-th column as a u32.
    h_cols: Vec<u32>,
    /// Number of trellis states: 2^m where m = n-k.
    num_states: usize,
    n: usize,
    k: usize,
}

impl std::fmt::Debug for BcjrDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BcjrDecoder")
            .field("n", &self.n)
            .field("k", &self.k)
            .field("num_states", &self.num_states)
            .finish()
    }
}

impl BcjrDecoder {
    /// Creates the decoder for the `m × n` parity-check matrix `h`, with `k = n - m`.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::TooManyParityChecks`] if `h` has more than 20 rows,
    /// a trellis of over 2^20 states.
    ///
    /// # Panics
    ///
    /// Panics if `h` has fewer columns than rows.
    pub fn new(h: &BitMatrix) -> Result<Self, CodeError> {
        let m = h.rows();
        let n = h.cols();
        assert!(
            n >= m,
            "Parity-check matrix has fewer columns than rows ({n} < {m})"
        );
        if m > MAX_PARITY_CHECKS {
            return Err(CodeError::TooManyParityChecks {
                checks: m,
                limit: MAX_PARITY_CHECKS,
            });
        }
        let k = n - m;
        let num_states = 1usize << m;

        let h_cols = h.cols_as_u32_masks();

        Ok(Self {
            h_cols,
            num_states,
            n,
            k,
        })
    }

    /// Returns the codeword length.
    pub fn n(&self) -> usize {
        self.n
    }

    /// Returns the message length (n - number of parity rows).
    pub fn k(&self) -> usize {
        self.k
    }

    /// Computes APP and extrinsic (APP minus input) LLRs; a positive LLR favours
    /// bit 0. `list_bler_prediction` and `query_count` of the result are `None`:
    /// the trellis sums over every codeword, without a list or queries.
    ///
    /// # Panics
    ///
    /// Panics if `combined_llrs.len() != n`.
    ///
    /// # Complexity
    ///
    /// O(n * 2^(n-k)) time and memory.
    pub fn decode_siso(&self, combined_llrs: &[Llr]) -> SisoResult {
        let n = self.n;
        assert_eq!(
            combined_llrs.len(),
            n,
            "Expected {} LLRs, got {}",
            n,
            combined_llrs.len()
        );

        let llr_vals: Vec<f32> = combined_llrs.iter().map(|l| l.value()).collect();

        let log_alpha = self.forward_pass(&llr_vals);

        let log_beta = self.backward_pass(&llr_vals);

        let mut app_llrs = Vec::with_capacity(n);
        let mut extrinsic_llrs = Vec::with_capacity(n);

        for i in 0..n {
            let log_gamma_0 = llr_vals[i] * 0.5;
            let log_gamma_1 = -llr_vals[i] * 0.5;
            let h_col = self.h_cols[i] as usize;

            let mut log_p0 = f32::NEG_INFINITY;
            let mut log_p1 = f32::NEG_INFINITY;

            for s in 0..self.num_states {
                let a = log_alpha[i][s];
                if a == f32::NEG_INFINITY {
                    continue;
                }

                // c_i = 0: state s -> s
                log_p0 = max_star(log_p0, a + log_gamma_0 + log_beta[i + 1][s]);

                // c_i = 1: state s -> s ^ h_col
                log_p1 = max_star(log_p1, a + log_gamma_1 + log_beta[i + 1][s ^ h_col]);
            }

            let l_app = log_p0 - log_p1;
            let l_ext = l_app - llr_vals[i];
            app_llrs.push(Llr::new(l_app));
            extrinsic_llrs.push(Llr::new(l_ext));
        }

        SisoResult {
            app_llrs,
            extrinsic_llrs,
            list_bler_prediction: None,
            query_count: None,
        }
    }

    /// Returns the (n+1) x num_states log-alpha metrics.
    fn forward_pass(&self, llr_vals: &[f32]) -> Vec<Vec<f32>> {
        let n = self.n;
        let ns = self.num_states;

        let mut log_alpha = vec![vec![f32::NEG_INFINITY; ns]; n + 1];
        log_alpha[0][0] = 0.0;

        for i in 0..n {
            let log_gamma_0 = llr_vals[i] * 0.5;
            let log_gamma_1 = -llr_vals[i] * 0.5;
            let h_col = self.h_cols[i] as usize;

            for s in 0..ns {
                let a = log_alpha[i][s];
                if a == f32::NEG_INFINITY {
                    continue;
                }

                // c_i = 0: state s -> s
                log_alpha[i + 1][s] = max_star(log_alpha[i + 1][s], a + log_gamma_0);

                // c_i = 1: state s -> s ^ h_col
                let s1 = s ^ h_col;
                log_alpha[i + 1][s1] = max_star(log_alpha[i + 1][s1], a + log_gamma_1);
            }

            normalize_log_probs(&mut log_alpha[i + 1]);
        }

        log_alpha
    }

    /// Returns the (n+1) x num_states log-beta metrics.
    fn backward_pass(&self, llr_vals: &[f32]) -> Vec<Vec<f32>> {
        let n = self.n;
        let ns = self.num_states;

        let mut log_beta = vec![vec![f32::NEG_INFINITY; ns]; n + 1];
        log_beta[n][0] = 0.0;

        for i in (0..n).rev() {
            let log_gamma_0 = llr_vals[i] * 0.5;
            let log_gamma_1 = -llr_vals[i] * 0.5;
            let h_col = self.h_cols[i] as usize;

            for s in 0..ns {
                // c_i = 0: state s -> s (forward), so backward: beta[i][s] += beta[i+1][s] * gamma_0
                let b_same = log_beta[i + 1][s];
                if b_same != f32::NEG_INFINITY {
                    log_beta[i][s] = max_star(log_beta[i][s], b_same + log_gamma_0);
                }

                // c_i = 1: state s -> s^h_col (forward), so backward: beta[i][s] += beta[i+1][s^h_col] * gamma_1
                let s1 = s ^ h_col;
                let b_xor = log_beta[i + 1][s1];
                if b_xor != f32::NEG_INFINITY {
                    log_beta[i][s] = max_star(log_beta[i][s], b_xor + log_gamma_1);
                }
            }

            normalize_log_probs(&mut log_beta[i]);
        }

        log_beta
    }
}

/// Jacobian logarithm max*(a, b) = max(a, b) + ln(1 + exp(-|a - b|)), which
/// equals ln(e^a + e^b); the correction term is omitted for |a - b| > 8.
#[inline]
fn max_star(a: f32, b: f32) -> f32 {
    if a == f32::NEG_INFINITY {
        return b;
    }
    if b == f32::NEG_INFINITY {
        return a;
    }
    let max_val = a.max(b);
    let diff = (a - b).abs();
    if diff > 8.0 {
        max_val
    } else {
        max_val + (-diff).exp().ln_1p()
    }
}

/// Subtracts the maximum, so the largest entry is 0.0; `NEG_INFINITY` entries stay.
fn normalize_log_probs(buf: &mut [f32]) {
    let max_val = buf.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max_val == f32::NEG_INFINITY {
        return;
    }
    for v in buf.iter_mut() {
        if *v != f32::NEG_INFINITY {
            *v -= max_val;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drm::DrmCode;
    use crate::traits::block::{BlockEncoder, ParityCheckMatrixAccess};
    use gf2_core::BitVec;

    #[test]
    #[should_panic(expected = "fewer columns than rows")]
    fn new_rejects_more_rows_than_columns() {
        BcjrDecoder::new(&BitMatrix::zeros(3, 2)).unwrap();
    }

    #[test]
    fn new_reports_a_trellis_beyond_its_row_limit() {
        assert_eq!(
            BcjrDecoder::new(&BitMatrix::zeros(21, 30)).err(),
            Some(CodeError::TooManyParityChecks {
                checks: 21,
                limit: 20
            })
        );
    }

    fn hamming74_h() -> BitMatrix {
        gf2_core::bitmatrix![
            1, 1, 0, 1, 1, 0, 0;
            1, 0, 1, 1, 0, 1, 0;
            0, 1, 1, 1, 0, 0, 1
        ]
    }

    /// All length-n words with zero syndrome, found by testing each of the 2^n words.
    fn enumerate_codewords(h: &BitMatrix) -> Vec<BitVec> {
        let n = h.cols();
        let mut codewords = Vec::new();
        for pattern in 0..(1u64 << n) {
            let mut word = BitVec::with_capacity(n);
            for j in 0..n {
                word.push_bit((pattern >> j) & 1 == 1);
            }
            let mut valid = true;
            for row in 0..h.rows() {
                let mut sum = false;
                for col in 0..n {
                    if h.get(row, col) && word.get(col) {
                        sum = !sum;
                    }
                }
                if sum {
                    valid = false;
                    break;
                }
            }
            if valid {
                codewords.push(word);
            }
        }
        codewords
    }

    /// APP LLRs by enumeration over all codewords.
    fn exhaustive_app_llrs(h: &BitMatrix, combined_llrs: &[f32]) -> Vec<f32> {
        let n = h.cols();
        let codewords = enumerate_codewords(h);

        // Up to a constant, log P(y_i | c_i=0) = L_i/2 and log P(y_i | c_i=1) = -L_i/2.
        let log_probs: Vec<f64> = codewords
            .iter()
            .map(|cw| {
                combined_llrs
                    .iter()
                    .enumerate()
                    .map(|(j, &l)| {
                        let l = l as f64;
                        if cw.get(j) {
                            -l / 2.0
                        } else {
                            l / 2.0
                        }
                    })
                    .sum()
            })
            .collect();

        (0..n)
            .map(|i| {
                let mut log_sum_0 = f64::NEG_INFINITY;
                let mut log_sum_1 = f64::NEG_INFINITY;
                for (j, cw) in codewords.iter().enumerate() {
                    if cw.get(i) {
                        log_sum_1 = log_sum_exp_f64(log_sum_1, log_probs[j]);
                    } else {
                        log_sum_0 = log_sum_exp_f64(log_sum_0, log_probs[j]);
                    }
                }
                (log_sum_0 - log_sum_1) as f32
            })
            .collect()
    }

    fn log_sum_exp_f64(a: f64, b: f64) -> f64 {
        if a == f64::NEG_INFINITY {
            return b;
        }
        if b == f64::NEG_INFINITY {
            return a;
        }
        let max_val = a.max(b);
        max_val + ((a - max_val).exp() + (b - max_val).exp()).ln()
    }

    /// The forward metric starts and ends at the zero state, and noiseless
    /// words keep their bits with an extrinsic value that agrees in sign.
    #[test]
    fn noiseless_drm_32_21_words_keep_their_bits() {
        let code = DrmCode::drm_32_21();
        let decoder = BcjrDecoder::new(&code.parity_check_matrix().unwrap()).unwrap();

        let log_alpha = decoder.forward_pass(&[10.0; 32]);
        assert!(log_alpha[0][0].is_finite());
        assert!(log_alpha[0][1..].iter().all(|&x| x == f32::NEG_INFINITY));
        let end = &log_alpha[32];
        assert!(end[1..].iter().all(|&other| end[0] > other + 5.0));

        let mut message = BitVec::zeros(21);
        (0..21).step_by(3).for_each(|i| message.set(i, true));
        for word in [BitVec::zeros(32), code.encode(&message).unwrap()] {
            let input: Vec<Llr> = (0..32)
                .map(|j| Llr::new(if word.get(j) { -10.0 } else { 10.0 }))
                .collect();
            let result = decoder.decode_siso(&input);
            assert_eq!(result.app_llrs.len(), 32);
            for (j, (app, extrinsic)) in result
                .app_llrs
                .iter()
                .zip(&result.extrinsic_llrs)
                .enumerate()
            {
                assert_eq!(app.hard_decision(), word.get(j), "bit {j}");
                assert_eq!(extrinsic.hard_decision(), word.get(j), "bit {j}");
                let difference = app.value() - input[j].value();
                assert!((extrinsic.value() - difference).abs() < 1e-4, "bit {j}");
            }
        }
    }

    #[test]
    fn test_hamming74_vs_exhaustive() {
        let h = hamming74_h();
        let decoder = BcjrDecoder::new(&h).unwrap();

        let test_vectors: Vec<Vec<f32>> = vec![
            vec![2.0, -1.5, 3.0, 0.5, -2.0, 1.0, -0.5],
            vec![-3.0, 2.0, 1.0, -1.0, 0.5, -2.5, 3.0],
            vec![1.5, 1.5, -2.0, 2.5, -1.0, 0.8, -1.5],
            vec![4.0, -3.0, 2.0, -1.0, 3.0, -2.0, 1.0],
            vec![-0.5, 0.5, -0.5, 0.5, -0.5, 0.5, -0.5],
            vec![5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0],
            vec![-5.0, -5.0, -5.0, -5.0, -5.0, -5.0, -5.0],
            vec![0.1, -0.1, 0.2, -0.3, 0.4, -0.5, 0.6],
        ];

        for (idx, llr_vals) in test_vectors.iter().enumerate() {
            let input: Vec<Llr> = llr_vals.iter().map(|&v| Llr::new(v)).collect();
            let result = decoder.decode_siso(&input);
            let expected = exhaustive_app_llrs(&h, llr_vals);

            for (j, (app, &exp)) in result.app_llrs.iter().zip(expected.iter()).enumerate() {
                let diff = (app.value() - exp).abs();
                assert!(
                    diff < 0.15,
                    "Vector {}, bit {}: BCJR={:.4}, exhaustive={:.4}, diff={:.4}",
                    idx,
                    j,
                    app.value(),
                    exp,
                    diff
                );
            }
        }
    }

    #[test]
    fn test_ebch_noiseless() {
        use crate::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
        use crate::traits::block::{
            BlockEncoder as CanonicalBlockEncoder, ParityCheckMatrixAccess,
        };
        use crate::transform::Extended;
        use gf2_core::field::extension::BinaryPrimeExt;
        use gf2_core::field::resources::ResourcePolicy;
        use gf2_core::gf2m::Gf2mField;

        let extension =
            BinaryPrimeExt::new(Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare))
                .expect("a valid binary BCH extension");
        let base = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(3)
                .expect("a positive BCH designed distance"),
        })
        .expect("a valid binary BCH construction");
        let code = Extended::new(base).expect("an extended BCH code fits in memory");
        let h = code
            .parity_check_matrix()
            .expect("extended BCH parity matrix");
        let decoder = BcjrDecoder::new(&h).unwrap();
        assert_eq!(decoder.n(), 16);
        assert_eq!(decoder.k(), 11);

        let mut msg = BitVec::with_capacity(11);
        for i in 0..11 {
            msg.push_bit(i % 2 == 0);
        }
        let cw = CanonicalBlockEncoder::encode(&code, &msg).expect("valid eBCH encode");

        let input: Vec<Llr> = (0..16)
            .map(|j| {
                if cw.get(j) {
                    Llr::new(-10.0)
                } else {
                    Llr::new(10.0)
                }
            })
            .collect();

        let result = decoder.decode_siso(&input);

        for (j, app) in result.app_llrs.iter().enumerate() {
            let hard = app.hard_decision();
            assert_eq!(
                hard,
                cw.get(j),
                "eBCH hard decision mismatch at bit {}: got {}, expected {}",
                j,
                hard,
                cw.get(j)
            );
        }
    }

    #[test]
    fn test_siso_result_metadata() {
        let h = hamming74_h();
        let decoder = BcjrDecoder::new(&h).unwrap();
        let input: Vec<Llr> = vec![Llr::new(3.0); 7];
        let result = decoder.decode_siso(&input);

        assert_eq!(result.list_bler_prediction, None);
        assert_eq!(result.query_count, None);
        assert_eq!(result.app_llrs.len(), 7);
        assert_eq!(result.extrinsic_llrs.len(), 7);
    }

    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_hamming74_bcjr_matches_exhaustive(
            llrs in proptest::collection::vec(-10.0f32..10.0f32, 7..=7)
        ) {
            let h = hamming74_h();
            let decoder = BcjrDecoder::new(&h).unwrap();
            let input: Vec<Llr> = llrs.iter().map(|&v| Llr::new(v)).collect();
            let result = decoder.decode_siso(&input);
            let expected = exhaustive_app_llrs(&h, &llrs);

            for (j, (app, &exp)) in result.app_llrs.iter().zip(expected.iter()).enumerate() {
                let diff = (app.value() - exp).abs();
                prop_assert!(
                    diff < 0.2,
                    "bit {}: BCJR={:.4}, exhaustive={:.4}, diff={:.4}",
                    j, app.value(), exp, diff
                );
            }
        }

        #[test]
        fn prop_extrinsic_identity(
            llrs in proptest::collection::vec(-5.0f32..5.0f32, 7..=7)
        ) {
            let h = hamming74_h();
            let decoder = BcjrDecoder::new(&h).unwrap();
            let input: Vec<Llr> = llrs.iter().map(|&v| Llr::new(v)).collect();
            let result = decoder.decode_siso(&input);

            for (j, ((app, ext), inp)) in result.app_llrs.iter()
                .zip(result.extrinsic_llrs.iter())
                .zip(input.iter())
                .enumerate()
            {
                let expected_ext = app.value() - inp.value();
                let diff = (ext.value() - expected_ext).abs();
                prop_assert!(
                    diff < 1e-4,
                    "bit {}: ext={:.4}, expected={:.4}, diff={:.6}",
                    j, ext.value(), expected_ext, diff
                );
            }
        }
    }
}

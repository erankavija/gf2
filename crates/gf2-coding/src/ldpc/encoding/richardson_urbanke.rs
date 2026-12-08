//! Systematic LDPC encoding from a dense parity matrix.

use crate::error::CodeError;
use crate::traits::block::{validate_batch, BatchEncoder, BlockCode};
use crate::CodeFingerprint;
use gf2_core::compute::{ComputeBackend, CpuBackend};
use gf2_core::gfp::Fp;
use gf2_core::sparse::SpBitMatrixDual;
use gf2_core::{BitMatrix, BitVec, PivotOrder};
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;

/// Error types for encoding preprocessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreprocessError {
    /// Matrix is not full rank
    RankDeficient,
    /// Matrix dimensions invalid
    InvalidDimensions,
    /// Gaussian elimination failed
    GaussianEliminationFailed,
}

impl fmt::Display for PreprocessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RankDeficient => write!(f, "Parity-check matrix is not full rank"),
            Self::InvalidDimensions => write!(f, "Invalid matrix dimensions"),
            Self::GaussianEliminationFailed => write!(f, "Gaussian elimination failed"),
        }
    }
}

impl std::error::Error for PreprocessError {}

/// The systematic layout of an LDPC code and the row reduction that fixes it.
///
/// A column carries parity when right-to-left pivoting of H gives it a pivot,
/// that is, when it is independent of the columns to its right; the other
/// columns carry the message, bit `i` at `message_cols[i]`.
pub(crate) struct SystematicReduction {
    /// Reduced row echelon form of H; row `j` has its pivot at `parity_cols[j]`.
    pub(crate) reduced: BitMatrix,
    /// Ascending.
    pub(crate) parity_cols: Vec<usize>,
    /// Ascending.
    pub(crate) message_cols: Vec<usize>,
}

impl SystematicReduction {
    /// # Errors
    ///
    /// [`PreprocessError::RankDeficient`] if the rank of `h` is below its row
    /// count.
    ///
    /// # Complexity
    ///
    /// O(m * n * min(m, n)) for the m × n matrix `h`.
    pub(crate) fn of(h: &BitMatrix) -> Result<Self, PreprocessError> {
        let reduction = h.rref_with_order(PivotOrder::RightToLeft);
        if reduction.rank != h.rows() {
            return Err(PreprocessError::RankDeficient);
        }

        let mut is_parity = vec![false; h.cols()];
        for &col in &reduction.pivot_cols {
            is_parity[col] = true;
        }
        let message_cols = (0..h.cols()).filter(|&col| !is_parity[col]).collect();

        Ok(Self {
            reduced: reduction.matrix,
            parity_cols: reduction.pivot_cols,
            message_cols,
        })
    }
}

/// Preprocessed systematic-encoding matrices of one LDPC code.
///
/// For G = [I_k | P] only the parity part P is stored, as a dense
/// [`BitMatrix`]; `generator()` reconstructs G by adjoining the identity.
#[derive(Clone)]
pub struct RuEncodingMatrices {
    /// Message dimension k
    k: usize,
    /// Codeword length n
    n: usize,
    /// Parity length r = n - k
    r: usize,
    /// Parity matrix P (k × r): parity = P^T × message
    parity_matrix: BitMatrix,
    /// Systematic bit positions (length k)
    /// For standard systematic codes: [0, 1, ..., k-1]
    systematic_cols: Vec<usize>,
    /// Parity bit positions (length r)
    /// For standard systematic codes: [k, k+1, ..., n-1]
    parity_cols: Vec<usize>,
    /// Starts of both coordinate runs when each map is contiguous and in bounds.
    contiguous_cols: Option<(usize, usize)>,
    /// Whether this is a systematic code
    is_systematic: bool,
    /// Content fingerprint over the dimensions, `P` and both column maps.
    fingerprint: CodeFingerprint,
}

impl std::fmt::Debug for RuEncodingMatrices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuEncodingMatrices")
            .field("n", &self.n)
            .field("k", &self.k)
            .field("is_systematic", &self.is_systematic)
            .finish_non_exhaustive()
    }
}

impl RuEncodingMatrices {
    /// Computes the parity part P of G = [I_k | P] from the parity-check
    /// matrix `h` (m × n), which is densified for the row reduction.
    ///
    /// # Errors
    ///
    /// [`PreprocessError::InvalidDimensions`] if `m == 0`, `n == 0` or
    /// `m >= n`; [`PreprocessError::RankDeficient`] if the rank of `h` is not `m`.
    ///
    /// # Complexity
    ///
    /// O(m * n * min(m, n)) for the row reduction of the dense m × n copy.
    pub fn preprocess(h: &SpBitMatrixDual) -> Result<Self, PreprocessError> {
        let m = h.rows();
        let n = h.cols();

        if m == 0 || n == 0 || m >= n {
            return Err(PreprocessError::InvalidDimensions);
        }

        let k = n - m;

        let mut h_dense = BitMatrix::zeros(m, n);
        for row in 0..m {
            for col_idx in h.row_iter(row) {
                h_dense.set(row, col_idx, true);
            }
        }

        Self::compute_generator_matrix(&h_dense, k, n)
    }

    /// Computes G = [I_k | P] with H·G^T = 0 from the [`SystematicReduction`]
    /// of `h`: P[i, j] = reduced[j, message_cols[i]].
    fn compute_generator_matrix(
        h: &BitMatrix,
        k: usize,
        n: usize,
    ) -> Result<Self, PreprocessError> {
        let m = h.rows();

        let SystematicReduction {
            reduced: h_work,
            parity_cols,
            message_cols,
        } = SystematicReduction::of(h)?;
        if message_cols.len() != k {
            return Err(PreprocessError::GaussianEliminationFailed);
        }

        let mut p = BitMatrix::zeros(k, m);

        for (i, &msg_col) in message_cols.iter().enumerate() {
            for j in 0..m {
                if h_work.get(j, msg_col) {
                    p.set(i, j, true);
                }
            }
        }
        Ok(Self::assemble(k, n, p, message_cols, parity_cols))
    }

    /// Encodes `message` (length k) into the length-n codeword that carries the
    /// message at the systematic positions and P^T × message at the parity
    /// positions.
    ///
    /// # Panics
    ///
    /// Panics if message length doesn't equal k.
    pub fn encode(&self, message: &BitVec) -> BitVec {
        assert_eq!(
            message.len(),
            self.k,
            "Message length must be k = {}",
            self.k
        );

        let mut codeword = BitVec::zeros(self.n);
        self.encode_scalar_into(message, &mut codeword);
        codeword
    }

    pub(crate) fn encode_scalar_into(&self, message: &BitVec, codeword: &mut BitVec) {
        let parity = self.parity_matrix.matvec_transpose(message);
        self.scatter(message, &parity, codeword);
    }

    /// Returns the codeword length n.
    pub fn n(&self) -> usize {
        self.n
    }

    /// Returns the message dimension k.
    pub fn k(&self) -> usize {
        self.k
    }

    /// Returns the parity length r = n - k.
    pub fn r(&self) -> usize {
        self.r
    }

    /// Returns the parity part P (k × r) of G = [I_k | P].
    pub fn parity_part(&self) -> &BitMatrix {
        &self.parity_matrix
    }

    /// Returns the full generator matrix G = [I_k | P], constructed and
    /// allocated on each call.
    pub fn generator(&self) -> SpBitMatrixDual {
        if !self.is_systematic {
            // Both constructors produce systematic codes.
            panic!("Non-systematic codes not yet implemented");
        }

        let mut edges = Vec::new();

        edges.extend(self.systematic_cols[..self.k].iter().copied().enumerate());

        for row in 0..self.k {
            for col in 0..self.r {
                if self.parity_matrix.get(row, col) {
                    edges.push((row, self.parity_cols[col]));
                }
            }
        }

        SpBitMatrixDual::from_coo(self.k, self.n, &edges)
    }

    /// Returns the systematic bit positions.
    pub fn systematic_cols(&self) -> &[usize] {
        &self.systematic_cols
    }

    /// Returns the parity bit positions.
    pub fn parity_cols(&self) -> &[usize] {
        &self.parity_cols
    }

    /// Returns whether this is a systematic code.
    pub fn is_systematic(&self) -> bool {
        self.is_systematic
    }

    /// Returns the number of non-zero entries in the parity part P.
    pub fn parity_nnz(&self) -> usize {
        let mut count = 0;
        for row in 0..self.k {
            for col in 0..self.r {
                if self.parity_matrix.get(row, col) {
                    count += 1;
                }
            }
        }
        count
    }

    /// Create encoding matrices from pre-computed components, as when loading
    /// from a cache.
    ///
    /// # Panics
    ///
    /// Panics if `n < k`, if `parity_matrix` is not k × (n − k), or if
    /// `systematic_cols` and `parity_cols` do not have lengths k and n − k.
    pub fn from_components(
        k: usize,
        n: usize,
        parity_matrix: BitMatrix,
        systematic_cols: Vec<usize>,
        parity_cols: Vec<usize>,
    ) -> Self {
        let r = n - k;
        assert_eq!(parity_matrix.rows(), k, "Parity matrix rows must equal k");
        assert_eq!(parity_matrix.cols(), r, "Parity matrix cols must equal r");
        assert_eq!(systematic_cols.len(), k, "Must have k systematic columns");
        assert_eq!(parity_cols.len(), r, "Must have r parity columns");

        Self::assemble(k, n, parity_matrix, systematic_cols, parity_cols)
    }

    /// Fingerprints validated components in O(k⌈r/64⌉ + n).
    fn assemble(
        k: usize,
        n: usize,
        parity_matrix: BitMatrix,
        systematic_cols: Vec<usize>,
        parity_cols: Vec<usize>,
    ) -> Self {
        let mut fingerprint = CodeFingerprint::new();
        for value in [k, n, parity_matrix.rows(), parity_matrix.cols()] {
            fingerprint.mix(value as u64);
        }
        for row in 0..parity_matrix.rows() {
            for &word in parity_matrix.row_words(row) {
                fingerprint.mix(word);
            }
        }
        for &col in systematic_cols.iter().chain(&parity_cols) {
            fingerprint.mix(col as u64);
        }
        let systematic_start = systematic_cols.first().copied().unwrap_or(0);
        let parity_start = parity_cols.first().copied().unwrap_or(0);
        let contiguous_cols = (systematic_start.checked_add(k).is_some_and(|end| end <= n)
            && parity_start.checked_add(n - k).is_some_and(|end| end <= n)
            && systematic_cols
                .windows(2)
                .all(|pair| pair[0].checked_add(1) == Some(pair[1]))
            && parity_cols
                .windows(2)
                .all(|pair| pair[0].checked_add(1) == Some(pair[1])))
        .then_some((systematic_start, parity_start));
        Self {
            k,
            n,
            r: n - k,
            parity_matrix,
            systematic_cols,
            parity_cols,
            contiguous_cols,
            is_systematic: true,
            fingerprint,
        }
    }

    /// Writes the message and `parity` at their column maps of `codeword`.
    fn scatter(&self, message: &BitVec, parity: &BitVec, codeword: &mut BitVec) {
        if let Some((systematic_start, parity_start)) = self.contiguous_cols {
            codeword.copy_bits(systematic_start, message, 0, self.k);
            codeword.copy_bits(parity_start, parity, 0, self.r);
        } else {
            for (i, &col) in self.systematic_cols.iter().enumerate() {
                codeword.set(col, message.get(i));
            }
            for (j, &col) in self.parity_cols.iter().enumerate() {
                codeword.set(col, parity.get(j));
            }
        }
    }

    /// Prepares scratch that runs its batch products on `backend`.
    fn workspace_on(&self, backend: Arc<dyn ComputeBackend>) -> RuEncodeWorkspace {
        RuEncodeWorkspace {
            fingerprint: self.fingerprint,
            k: self.k,
            n: self.n,
            backend,
        }
    }
}

/// Batch-encoding scratch of one [`RuEncodingMatrices`]: its content fingerprint,
/// dimensions and the [`ComputeBackend`] that runs the batch parity product.
///
/// A workspace is compatible with every [`RuEncodingMatrices`] of equal
/// dimensions, parity part and column maps, however it was built.
#[derive(Clone)]
pub struct RuEncodeWorkspace {
    fingerprint: CodeFingerprint,
    k: usize,
    n: usize,
    backend: Arc<dyn ComputeBackend>,
}

impl RuEncodeWorkspace {
    /// Runs later batch products on `backend`; workers built together share
    /// one backend until each is reconfigured.
    pub fn set_backend(&mut self, backend: Arc<dyn ComputeBackend>) {
        self.backend = backend;
    }
}

impl fmt::Debug for RuEncodeWorkspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuEncodeWorkspace")
            .field("fingerprint", &self.fingerprint)
            .field("k", &self.k)
            .field("n", &self.n)
            .field("backend", &self.backend.name())
            .finish()
    }
}

impl BlockCode for RuEncodingMatrices {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Fp<2> {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        self.k
    }

    fn n(&self) -> usize {
        self.n
    }
}

/// Batch encoding in the layout of [`RuEncodingMatrices::systematic_cols`] and
/// [`RuEncodingMatrices::parity_cols`], equal to [`RuEncodingMatrices::encode`].
///
/// Preparation is [`RuEncodingMatrices::preprocess`] or
/// [`RuEncodingMatrices::from_components`]; a workspace costs O(1) and starts
/// on [`CpuBackend`]. Validation costs O(b) for `b` messages. Each `_into` call
/// dispatches one [`ComputeBackend::batch_matvec_transpose`] and scatters its
/// parities: on the dense CPU backend O(k⌈(n−k)/64⌉ + n) per message, with
/// O(b(n−k)) transient parity bits that the backend allocates. Other backends
/// carry their own product costs and panic contracts.
impl BatchEncoder for RuEncodingMatrices {
    type EncodeWorkspace = RuEncodeWorkspace;
    type EncodeError = CodeError;

    fn encode_workspace(&self) -> Result<RuEncodeWorkspace, CodeError> {
        Ok(self.workspace_on(Arc::new(CpuBackend::new())))
    }

    /// Builds `workers` workspaces that share one [`CpuBackend`].
    fn encode_workspaces(
        &self,
        workers: NonZeroUsize,
    ) -> Result<Vec<RuEncodeWorkspace>, CodeError> {
        let backend: Arc<dyn ComputeBackend> = Arc::new(CpuBackend::new());
        Ok((0..workers.get())
            .map(|_| self.workspace_on(backend.clone()))
            .collect())
    }

    /// # Errors
    ///
    /// [`CodeError::BufferLengthMismatch`] for mismatched counts or lengths and
    /// [`CodeError::ShapeMismatch`] for scratch of other content.
    fn encode_batch_into(
        &self,
        messages: &[BitVec],
        workspace: &mut RuEncodeWorkspace,
        codewords: &mut [BitVec],
    ) -> Result<(), CodeError> {
        if workspace.fingerprint != self.fingerprint {
            return Err(CodeError::ShapeMismatch {
                expected_rows: self.k,
                expected_cols: self.n,
                actual_rows: workspace.k,
                actual_cols: workspace.n,
            });
        }
        validate_batch(self, messages, codewords)?;
        if messages.is_empty() {
            return Ok(());
        }
        let parities = workspace
            .backend
            .batch_matvec_transpose(&self.parity_matrix, messages);
        for ((message, parity), codeword) in messages.iter().zip(&parities).zip(codewords) {
            self.scatter(message, parity, codeword);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::sparse::SpBitMatrixDual;

    fn simple_hamming_7_4_h() -> SpBitMatrixDual {
        let edges = vec![
            (0, 0),
            (0, 2),
            (0, 3),
            (0, 4),
            (1, 1),
            (1, 3),
            (1, 5),
            (2, 2),
            (2, 3),
            (2, 6),
        ];
        SpBitMatrixDual::from_coo(3, 7, &edges)
    }

    #[test]
    fn ru_workspaces_fingerprint_parity_and_columns() {
        let build = |first_parity, parity_cols| {
            let mut parity = BitMatrix::zeros(1, 2);
            parity.set(0, first_parity, true);
            RuEncodingMatrices::from_components(1, 3, parity, vec![0], parity_cols)
        };
        let same = || build(0, vec![1, 2]);
        let fingerprint = |code: &RuEncodingMatrices| code.encode_workspace().unwrap().fingerprint;
        for different in [build(1, vec![1, 2]), build(0, vec![2, 1])] {
            crate::fingerprint::assert_fingerprint_contract(same, different, fingerprint);
        }
    }

    #[test]
    fn test_preprocess_simple() {
        let h = simple_hamming_7_4_h();
        let result = RuEncodingMatrices::preprocess(&h);
        assert!(result.is_ok());

        let matrices = result.unwrap();
        assert_eq!(matrices.k(), 4);
        assert_eq!(matrices.n(), 7);
        assert_eq!(matrices.r(), 3);
    }

    #[test]
    fn test_encoding_produces_valid_codewords() {
        let h = simple_hamming_7_4_h();
        let matrices = RuEncodingMatrices::preprocess(&h).unwrap();

        for msg_val in 0u8..16 {
            let mut message = BitVec::new();
            for i in 0..4 {
                message.push_bit((msg_val >> i) & 1 == 1);
            }

            let codeword = matrices.encode(&message);
            assert_eq!(codeword.len(), 7);

            let syndrome = h.matvec(&codeword);
            assert_eq!(
                syndrome.count_ones(),
                0,
                "Codeword for message {} must satisfy H·c = 0",
                msg_val
            );
        }
    }

    #[test]
    fn test_standard_hamming_7_4() {
        // Standard Hamming [7,4] H matrix
        let edges = vec![
            (0, 0),
            (0, 1),
            (0, 3),
            (0, 4),
            (1, 0),
            (1, 2),
            (1, 3),
            (1, 5),
            (2, 1),
            (2, 2),
            (2, 3),
            (2, 6),
        ];
        let h = SpBitMatrixDual::from_coo(3, 7, &edges);
        let matrices = RuEncodingMatrices::preprocess(&h).unwrap();

        assert_eq!(matrices.k(), 4);
        assert_eq!(matrices.n(), 7);

        for msg_val in 0u8..16 {
            let mut message = BitVec::new();
            for i in 0..4 {
                message.push_bit((msg_val >> i) & 1 == 1);
            }

            let codeword = matrices.encode(&message);
            let syndrome = h.matvec(&codeword);
            assert_eq!(
                syndrome.count_ones(),
                0,
                "Standard Hamming codeword must be valid"
            );
        }
    }

    #[test]
    fn test_generator_is_sparse() {
        let h = simple_hamming_7_4_h();
        let matrices = RuEncodingMatrices::preprocess(&h).unwrap();

        let nnz = matrices.parity_nnz();
        assert!(nnz <= 20, "Generator should be sparse, got {} edges", nnz);

        let density = nnz as f64 / (matrices.k() * matrices.n()) as f64;
        assert!(
            density < 0.7,
            "Generator density {:.2}% should be < 70%",
            density * 100.0
        );

        eprintln!(
            "Generator matrix: {} edges, {:.1}% density",
            nnz,
            density * 100.0
        );
    }

    #[test]
    fn test_sparse_matvec_transpose() {
        let h = simple_hamming_7_4_h();
        let matrices = RuEncodingMatrices::preprocess(&h).unwrap();

        let zero_msg = BitVec::zeros(4);
        let zero_codeword = matrices.encode(&zero_msg);
        assert_eq!(
            zero_codeword.count_ones(),
            0,
            "Zero message should produce zero codeword"
        );

        for bit_pos in 0..4 {
            let mut message = BitVec::zeros(4);
            message.set(bit_pos, true);

            let codeword = matrices.encode(&message);

            let syndrome = h.matvec(&codeword);
            assert_eq!(
                syndrome.count_ones(),
                0,
                "Single-bit message must produce valid codeword"
            );
        }
    }

    #[test]
    fn test_sparse_encoding_performance() {
        let h = simple_hamming_7_4_h();
        let matrices = RuEncodingMatrices::preprocess(&h).unwrap();

        let mut message = BitVec::new();
        for _ in 0..4 {
            message.push_bit(true);
        }

        let _codeword = matrices.encode(&message);
    }

    #[test]
    fn scatter_matches_bitwise_writer_for_contiguous_and_permuted_maps() {
        for n in [0, 1, 63, 64, 65] {
            let k = n / 2;
            let r = n - k;
            let map_sets = [
                ((0..k).collect::<Vec<_>>(), (k..n).collect::<Vec<_>>()),
                (
                    (0..k).rev().collect::<Vec<_>>(),
                    (k..n).rev().collect::<Vec<_>>(),
                ),
            ];

            for (systematic_cols, parity_cols) in map_sets {
                let matrices = RuEncodingMatrices::from_components(
                    k,
                    n,
                    BitMatrix::zeros(k, r),
                    systematic_cols.clone(),
                    parity_cols.clone(),
                );

                for pattern in 0..4 {
                    let mut message = BitVec::zeros(k);
                    let mut parity = BitVec::zeros(r);
                    for i in 0..k {
                        let bit = match pattern {
                            0 => false,
                            1 => true,
                            2 => i % 2 == 0,
                            _ => (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 61) & 1 != 0,
                        };
                        message.set(i, bit);
                    }
                    for i in 0..r {
                        let bit = match pattern {
                            0 => false,
                            1 => true,
                            2 => i % 2 == 0,
                            _ => (i.wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 61) & 1 != 0,
                        };
                        parity.set(i, bit);
                    }

                    let mut expected = BitVec::ones(n);
                    let mut actual = expected.clone();
                    if n != 0 {
                        actual.rank(n - 1);
                    }
                    for (i, &col) in systematic_cols.iter().enumerate() {
                        expected.set(col, message.get(i));
                    }
                    for (i, &col) in parity_cols.iter().enumerate() {
                        expected.set(col, parity.get(i));
                    }

                    matrices.scatter(&message, &parity, &mut actual);
                    assert_eq!(actual.words(), expected.words(), "n={n}, pattern={pattern}");
                    assert_eq!(actual, expected, "n={n}, pattern={pattern}");
                    if n % 64 != 0 && n != 0 {
                        assert_eq!(
                            actual.words().last().copied().unwrap() >> (n % 64),
                            0,
                            "tail padding for n={n}, pattern={pattern}"
                        );
                    }
                    for i in 0..n {
                        assert_eq!(actual.rank(i), expected.rank(i), "rank n={n}, i={i}");
                    }
                    for i in 0..actual.count_ones() {
                        assert_eq!(actual.select(i), expected.select(i), "select n={n}, i={i}");
                    }
                    assert_eq!(actual.select(actual.count_ones()), None);
                }
            }
        }

        let overlap = RuEncodingMatrices::from_components(
            2,
            4,
            BitMatrix::zeros(2, 2),
            vec![0, 1],
            vec![1, 2],
        );
        let mut output = BitVec::ones(4);
        overlap.scatter(&BitVec::ones(2), &BitVec::zeros(2), &mut output);
        assert_eq!(output.words(), &[0b1001]);
    }
}

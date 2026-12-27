//! LDPC codes over sparse parity-check matrices: code construction,
//! belief-propagation decoding and systematic encoding.

use crate::error::{CodeCapability, CodeError};
use crate::ldpc::edge_layout::EdgeLayout;
use crate::ldpc::encoding::{PreprocessError, RuEncodeWorkspace, RuEncodingMatrices};
use crate::ldpc::flooding_profile::FloodingProfile;
use crate::ldpc::min_sum::{min_sum_check_row, MinSumRule};
use crate::ldpc::nr_5g::NrBaseGraph;
use crate::llr::Llr;
use crate::traits::block::{
    copy_binary_matrix, validate_batch, validate_length, validate_matrix_shape, BatchEncoder,
    BlockCode, BlockEncoder, GeneratorMatrixAccess, ParityCheckMatrixAccess,
};
pub use crate::traits::DecodeIntoResult;
use crate::traits::{DecoderResult, IterativeSoftDecoder, SoftDecoder};
use crate::transform::CoordinateMap;
use crate::CodeFingerprint;
use gf2_core::gfp::Fp;
use gf2_core::sparse::SpBitMatrixDual;
use gf2_core::{BitMatrix, BitVec};
use std::num::NonZeroUsize;
use std::sync::{Arc, OnceLock};

/// An LDPC code defined by its sparse m × n parity-check matrix.
///
/// # Examples
///
/// Decode a 5G NR mother-code frame from channel log-likelihood ratios.
///
/// ```
/// use gf2_coding::ldpc::nr_5g::NrBaseGraph;
/// use gf2_coding::ldpc::{LayeredDecoder, LdpcCode, LdpcEncoder};
/// use gf2_coding::llr::Llr;
/// use gf2_coding::traits::block::BlockEncoder;
/// use gf2_core::BitVec;
///
/// let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 8);
/// let mut decoder = LayeredDecoder::new(&code).unwrap();
/// let encoder = LdpcEncoder::new(code.clone()).unwrap();
/// let mut message = BitVec::zeros(code.k());
/// message.set(0, true);
/// let sent = encoder.encode(&message).unwrap();
/// let llrs: Vec<_> = (0..code.n())
///     .map(|i| Llr::new(if sent.get(i) { -5.0 } else { 5.0 }))
///     .collect();
///
/// let mut decoded = BitVec::zeros(code.n());
/// let outcome = decoder.decode_codeword_into(&llrs, 20, &mut decoded);
/// assert!(outcome.converged);
/// assert_eq!(decoded, sent);
/// ```
#[derive(Clone)]
pub struct LdpcCode {
    /// Sparse parity-check matrix in dual representation
    h: SpBitMatrixDual,
    qc: Option<std::sync::Arc<QuasiCyclicLdpc>>,
    pub(super) flooding_profile: Option<FloodingProfile>,
    /// Number of variable nodes (codeword length)
    n: usize,
    /// Number of check nodes (parity checks)
    m: usize,
    /// Cached generator matrix (computed lazily)
    #[allow(clippy::type_complexity)]
    cached_generator: Arc<OnceLock<Result<BitMatrix, CodeError>>>,
    /// Cached systematic column positions: the k column indices in the full
    /// codeword that carry message bits.
    cached_systematic_cols: Arc<OnceLock<Result<Vec<usize>, PreprocessError>>>,
    /// Encoder preparation, built once and shared by clones.
    prepared_encoder: Arc<OnceLock<Result<EncoderImpl, PreprocessError>>>,
    /// Fingerprint of H, computed at construction so workspace checks
    /// never prepare or allocate.
    fingerprint: CodeFingerprint,
}

impl std::fmt::Debug for LdpcCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LdpcCode")
            .field("n", &self.n)
            .field("m", &self.m)
            .field("edges", &self.h.nnz())
            .field("quasi_cyclic", &self.qc.is_some())
            .finish_non_exhaustive()
    }
}

impl LdpcCode {
    /// Creates an LDPC code from the (check, variable) edges of an m × n
    /// parity-check matrix.
    ///
    /// Beyond building H, construction stamps its content for batch-workspace
    /// checks in one O(m + nnz(H)) traversal.
    ///
    /// # Panics
    ///
    /// Panics if an edge lies outside `m × n`.
    pub fn from_edges(m: usize, n: usize, edges: &[(usize, usize)]) -> Self {
        let h = SpBitMatrixDual::from_coo(m, n, edges);
        Self {
            fingerprint: crate::ldpc::encoding::parity_check_fingerprint(&h),
            h,
            qc: None,
            flooding_profile: None,
            n,
            m,
            cached_generator: Arc::new(OnceLock::new()),
            cached_systematic_cols: Arc::new(OnceLock::new()),
            prepared_encoder: Arc::new(OnceLock::new()),
        }
    }

    /// Standard flooding-normalization identity retained by the constructors.
    /// Returns `None` for codes constructed from raw parity-check matrices.
    pub fn flooding_profile(&self) -> Option<FloodingProfile> {
        self.flooding_profile
    }

    /// Returns the codeword length (number of variable nodes).
    pub fn n(&self) -> usize {
        self.n
    }

    /// Returns the number of check nodes.
    pub fn m(&self) -> usize {
        self.m
    }

    /// Returns the message dimension (for full-rank H).
    pub fn k(&self) -> usize {
        self.n.saturating_sub(self.m)
    }

    /// Returns the code rate k/n.
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n as f64
    }

    /// Computes the syndrome of a codeword: s = H × c over GF(2).
    ///
    /// Returns a zero vector if c is a valid codeword.
    pub fn syndrome(&self, codeword: &BitVec) -> BitVec {
        assert_eq!(codeword.len(), self.n, "Codeword length must equal n");
        self.h.matvec(codeword)
    }

    /// Tests for zero syndrome without allocating, stopping at the first failed check.
    ///
    /// # Panics
    ///
    /// Panics if the codeword length differs from [`Self::n`].
    pub fn is_valid_codeword(&self, codeword: &BitVec) -> bool {
        assert_eq!(codeword.len(), self.n, "Codeword length must equal n");
        self.h.matvec_is_zero(codeword)
    }

    /// Borrows the sparse Tanner-graph checks, including any dependent rows.
    pub fn tanner_matrix(&self) -> &SpBitMatrixDual {
        &self.h
    }

    /// Creates an LDPC code from a quasi-cyclic structure, transferring its
    /// standard constructor provenance to the code's authoritative flooding
    /// profile. The retained QC structure contains only matrix structure.
    pub fn from_quasi_cyclic(qc: &QuasiCyclicLdpc) -> Self {
        let edges = qc.to_edges();
        let m = qc.expanded_rows();
        let n = qc.expanded_cols();
        let mut code = Self::from_edges(m, n, &edges);
        code.flooding_profile = qc.constructor_profile;
        let mut structure = qc.clone();
        structure.constructor_profile = None;
        code.qc = Some(std::sync::Arc::new(structure));
        code
    }

    /// The QC description retained by the standard constructors,
    /// [`Self::from_quasi_cyclic`] or [`Self::attach_quasi_cyclic`].
    ///
    /// [`Self::flooding_profile`] is authoritative. Constructor provenance is
    /// cleared from this structure, so rebuilding it with [`Self::from_quasi_cyclic`]
    /// produces a code with `None` as its profile. Returns `None` for codes
    /// whose QC structure has been dropped or was never attached.
    pub fn quasi_cyclic(&self) -> Option<&QuasiCyclicLdpc> {
        self.qc.as_deref()
    }

    /// Drops the retained QC structure; the parity-check matrix is unchanged,
    /// and the batch decoder routes the code as one without the structure.
    #[must_use]
    pub fn without_quasi_cyclic(mut self) -> Self {
        self.qc = None;
        self
    }

    /// Retains `qc` when its expansion under its row and column orders is
    /// exactly this code's parity-check matrix, and returns whether it does;
    /// a mismatch leaves the code unchanged. Takes O(B + E log E) time for B
    /// circulants and E edges.
    #[must_use]
    pub fn attach_quasi_cyclic(&mut self, qc: &QuasiCyclicLdpc) -> bool {
        if qc.expanded_rows() != self.m || qc.expanded_cols() != self.n {
            return false;
        }
        let lifted = SpBitMatrixDual::from_coo(self.m, self.n, &qc.to_edges());
        let equal = (0..self.m).all(|row| {
            let sorted = |matrix: &SpBitMatrixDual| {
                let mut columns: Vec<_> = matrix.row_iter(row).collect();
                columns.sort_unstable();
                columns
            };
            sorted(&lifted) == sorted(&self.h)
        });
        if equal {
            let mut structure = qc.clone();
            structure.constructor_profile = None;
            self.qc = Some(std::sync::Arc::new(structure));
        }
        equal
    }

    /// Creates a 5G NR mother code and retains its quasi-cyclic structure
    /// for decoding. See [`QuasiCyclicLdpc::nr_5g`] for the lifting rule.
    /// Construction takes O(`lifting_factor`) time and space for either
    /// fixed base graph.
    ///
    /// # Panics
    ///
    /// Panics if `lifting_factor` is
    /// outside the [5G NR lifting sizes](super::nr_5g::all_lifting_sizes).
    pub fn nr_5g(base_graph: NrBaseGraph, lifting_factor: usize) -> Self {
        Self::from_quasi_cyclic(&QuasiCyclicLdpc::nr_5g(base_graph, lifting_factor))
    }

    /// Creates a DVB-T2 short frame LDPC code (n=16200) from the
    /// `@/citation/Etsi2015` tables, retaining the block description of
    /// [`Self::quasi_cyclic`] with Z = 360.
    pub fn dvb_t2_short(rate: crate::bch::CodeRate) -> Self {
        use crate::ldpc::dvb_t2::{builder, dvb_t2_matrices, params, FrameSize};

        let params = params::DvbParams::for_code(FrameSize::Short, rate);
        let table = dvb_t2_matrices::code_table(FrameSize::Short, rate);

        let edges = builder::build_dvb_edges(table, &params);
        let mut code = Self::from_edges(params.m, params.n, &edges);
        code.qc = Some(std::sync::Arc::new(builder::build_dvb_quasi_cyclic(
            table, &params,
        )));
        code.flooding_profile = Some(FloodingProfile::DvbT2 {
            frame_size: FrameSize::Short,
            rate,
        });
        code
    }

    /// Creates a DVB-T2 normal frame LDPC code (n=64800) from the
    /// `@/citation/Etsi2015` tables, retaining the block description of
    /// [`Self::quasi_cyclic`] with Z = 360.
    pub fn dvb_t2_normal(rate: crate::bch::CodeRate) -> Self {
        use crate::ldpc::dvb_t2::{builder, dvb_t2_matrices, params, FrameSize};

        let params = params::DvbParams::for_code(FrameSize::Normal, rate);
        let table = dvb_t2_matrices::code_table(FrameSize::Normal, rate);

        let edges = builder::build_dvb_edges(table, &params);
        let mut code = Self::from_edges(params.m, params.n, &edges);
        code.qc = Some(std::sync::Arc::new(builder::build_dvb_quasi_cyclic(
            table, &params,
        )));
        code.flooding_profile = Some(FloodingProfile::DvbT2 {
            frame_size: FrameSize::Normal,
            rate,
        });
        code
    }

    /// Computes the k × n generator matrix whose row `i` is the codeword
    /// [`LdpcEncoder`] gives the unit message `i`, from the
    /// [`SystematicReduction`](crate::ldpc::encoding::SystematicReduction) of H.
    ///
    /// Returns None if H is not full rank.
    fn compute_generator_matrix(&self) -> Option<gf2_core::BitMatrix> {
        use crate::ldpc::encoding::SystematicReduction;
        use gf2_core::BitMatrix;

        let k = self.k();

        if k == 0 {
            return Some(BitMatrix::zeros(0, self.n));
        }

        let SystematicReduction {
            reduced,
            parity_cols,
            message_cols,
        } = SystematicReduction::of(&self.h.to_dense()).ok()?;

        let mut g = BitMatrix::zeros(k, self.n);
        for (i, &message_col) in message_cols.iter().enumerate() {
            g.set(i, message_col, true);
            for (row, &parity_col) in parity_cols.iter().enumerate() {
                if reduced.get(row, message_col) {
                    g.set(i, parity_col, true);
                }
            }
        }

        Some(g)
    }

    /// Returns the codeword positions, in message order, that
    /// [`LdpcEncoder`] uses. Entry `i` gives the position of message bit `i`.
    ///
    /// # Panics
    ///
    /// Panics if `k > 0` and H is rank deficient.
    ///
    /// # Complexity
    ///
    /// The first call costs O(nnz(H) + k) for a dual-diagonal parity part or
    /// O(k + m·n·min(m, n)) for row reduction. Later calls take O(1).
    pub fn systematic_positions(&self) -> &[usize] {
        self.try_systematic_positions()
            .expect("LDPC parity-check matrix is not full rank")
    }

    fn try_systematic_positions(&self) -> Result<&[usize], CodeError> {
        self.cached_systematic_cols
            .get_or_init(|| crate::ldpc::encoding::message_cols(&self.h))
            .as_deref()
            .map_err(|_| CodeError::CapabilityUnavailable {
                capability: CodeCapability::GeneratorMatrix,
            })
    }

    fn cached_generator(&self) -> Result<&BitMatrix, CodeError> {
        self.cached_generator
            .get_or_init(|| {
                self.compute_generator_matrix()
                    .ok_or(CodeError::CapabilityUnavailable {
                        capability: CodeCapability::GeneratorMatrix,
                    })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn message_from_codeword(&self, decoded: &BitVec) -> BitVec {
        let cols = self.systematic_positions();
        let mut message = BitVec::with_capacity(cols.len());
        for &col in cols {
            message.push_bit(decoded.get(col));
        }
        message
    }
}

impl GeneratorMatrixAccess for LdpcCode {
    type GeneratorMatrix = BitMatrix;

    fn generator_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        validate_matrix_shape(out, self.k(), self.n)?;
        copy_binary_matrix(self.cached_generator()?, out)
    }

    /// Materializes the generator in the encoder's message-coordinate order.
    /// Clones reuse the first successful reduction of the parity-check matrix.
    fn generator_matrix(&self) -> Result<BitMatrix, CodeError> {
        self.cached_generator().cloned()
    }

    fn is_systematic(&self) -> Result<bool, CodeError> {
        self.try_systematic_positions()?;
        Ok(true)
    }

    fn has_canonical_message_order(&self) -> Result<bool, CodeError> {
        Ok(self
            .try_systematic_positions()?
            .iter()
            .copied()
            .eq(0..self.k()))
    }
}

/// The rows of RREF give each column's coordinates in the leftmost
/// independent columns. Stream those columns into an echelon basis, keeping
/// their coordinates alongside them. The last row is reusable scratch.
pub(crate) struct CheckBasis {
    vectors: BitMatrix,
    checks: usize,
    rank: usize,
}

impl CheckBasis {
    pub(crate) fn new(checks: usize) -> Self {
        Self {
            vectors: BitMatrix::zeros(checks + 1, 2 * checks),
            checks,
            rank: 0,
        }
    }

    fn reduce(&mut self, ones: impl Iterator<Item = usize>) -> Option<usize> {
        let scratch = self.checks;
        self.vectors.row_words_mut(scratch).fill(0);
        for row in ones {
            self.vectors.set(scratch, row, true);
        }
        for row in 0..self.checks {
            if self.vectors.get(scratch, row) {
                if !self.vectors.get(row, row) {
                    return Some(row);
                }
                self.vectors.row_xor(scratch, row);
            }
        }
        None
    }

    pub(crate) fn insert(&mut self, ones: impl Iterator<Item = usize>) {
        if let Some(pivot) = self.reduce(ones) {
            self.vectors.set(self.checks, self.checks + self.rank, true);
            self.vectors.swap_rows(pivot, self.checks);
            self.rank += 1;
        }
    }

    pub(crate) fn write_column(
        &mut self,
        ones: impl Iterator<Item = usize>,
        out: &mut BitMatrix,
        col: usize,
    ) {
        let remaining = self.reduce(ones);
        debug_assert!(remaining.is_none());
        debug_assert_eq!(self.rank, out.rows());
        for row in 0..self.rank {
            out.set(row, col, self.vectors.get(self.checks, self.checks + row));
        }
    }
}

impl ParityCheckMatrixAccess for LdpcCode {
    type ParityCheckMatrix = BitMatrix;

    /// Projects staircase checks directly. General checks use quadratic
    /// space in the redundancy to preserve pivots in deleted columns.
    fn parity_check_columns_into(
        &self,
        columns: &CoordinateMap,
        out: &mut BitMatrix,
    ) -> Result<(), CodeError> {
        crate::traits::block::validate_check_columns(self, columns, out)?;
        if crate::ldpc::encoding::ira::has_dual_diagonal_parity(&self.h, self.k()) {
            for row in 0..out.rows() {
                out.row_words_mut(row).fill(0);
            }
            for col in 0..out.cols() {
                for row in self.h.col_iter(columns.mother_position(col)?) {
                    out.set(row, col, true);
                }
            }
            return Ok(());
        }

        let mut basis = CheckBasis::new(out.rows());
        if self.m > self.n {
            // In the full-column-rank case the independent RREF rows form I.
            for row in 0..self.m {
                basis.insert(self.h.row_iter(row));
                if basis.rank == self.n {
                    break;
                }
            }
        } else {
            for col in 0..self.n {
                basis.insert(self.h.col_iter(col));
                if basis.rank == self.m {
                    break;
                }
            }
        }
        if basis.rank != out.rows() {
            return Err(CodeError::CapabilityUnavailable {
                capability: CodeCapability::ParityCheckMatrix,
            });
        }
        for col in 0..out.cols() {
            let source = columns.mother_position(col)?;
            if self.m > self.n {
                for row in 0..out.rows() {
                    out.set(row, col, row == source);
                }
            } else {
                basis.write_column(self.h.col_iter(source), out, col);
            }
        }
        Ok(())
    }

    /// Writes a full-rank check matrix in codeword coordinates.
    ///
    /// The IRA staircase proves full rank directly. Other codes use
    /// elimination in O(m · n · min(m, n)) bit operations and return
    /// an unavailable capability error if the rank disagrees with n - k.
    fn parity_check_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        let rows = self.redundancy();
        validate_matrix_shape(out, rows, self.n)?;
        if crate::ldpc::encoding::ira::has_dual_diagonal_parity(&self.h, self.k()) {
            for row in 0..rows {
                out.row_words_mut(row).fill(0);
                for col in self.h.row_iter(row) {
                    out.set(row, col, true);
                }
            }
        } else {
            let matrix = self.h.to_dense();
            let (reduced, rank) = matrix.rref();
            if rank != rows {
                return Err(CodeError::CapabilityUnavailable {
                    capability: CodeCapability::ParityCheckMatrix,
                });
            }
            for row in 0..rows {
                out.row_words_mut(row)
                    .copy_from_slice(reduced.row_words(row));
            }
        }
        Ok(())
    }
}

/// A circulant matrix for quasi-cyclic LDPC codes.
///
/// For a Z×Z circulant with shift s, the first row has a single 1 in column s,
/// and each subsequent row shifts right by one position (with wraparound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CirculantMatrix {
    /// Right-shift amount (0 = identity)
    shift: usize,
    /// Size of the circulant (Z×Z)
    size: usize,
}

impl CirculantMatrix {
    /// Creates a `size × size` circulant with right shift `shift`.
    pub fn new(shift: usize, size: usize) -> Self {
        Self { shift, size }
    }

    /// Returns the shift value.
    pub fn shift(&self) -> usize {
        self.shift
    }

    /// Returns the size of the circulant.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Generates the (row, col) edges of this circulant placed at block
    /// (`base_row`, `base_col`) of a larger matrix.
    pub fn to_edges(&self, base_row: usize, base_col: usize) -> Vec<(usize, usize)> {
        let row_offset = base_row * self.size;
        let col_offset = base_col * self.size;

        (0..self.size)
            .map(|i| {
                let row = row_offset + i;
                let col = col_offset + ((i + self.shift) % self.size);
                (row, col)
            })
            .collect()
    }
}

/// One circulant of a [`QuasiCyclicLdpc`] block description.
///
/// Lifted row `i` of block (`row_block`, `col_block`) joins lifted column
/// `(i + shift) mod Z` of that block, except at the masked rows, which have no
/// entry in this circulant.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct QcCirculant {
    row_block: usize,
    col_block: usize,
    shift: usize,
    masked_rows: Vec<usize>,
}

impl std::fmt::Debug for QcCirculant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QcCirculant")
            .field("row_block", &self.row_block)
            .field("col_block", &self.col_block)
            .field("shift", &self.shift)
            .field("masked_rows", &self.masked_rows.len())
            .finish()
    }
}

impl QcCirculant {
    /// A full circulant permutation block.
    #[must_use]
    pub fn new(row_block: usize, col_block: usize, shift: usize) -> Self {
        Self {
            row_block,
            col_block,
            shift,
            masked_rows: Vec::new(),
        }
    }

    /// Removes the entries of the given lifted rows of the block; the rows are
    /// kept sorted and unique.
    #[must_use]
    pub fn with_masked_rows(mut self, mut rows: Vec<usize>) -> Self {
        rows.sort_unstable();
        rows.dedup();
        self.masked_rows = rows;
        self
    }

    /// The base row of the block.
    #[must_use]
    pub fn row_block(&self) -> usize {
        self.row_block
    }

    /// The base column of the block.
    #[must_use]
    pub fn col_block(&self) -> usize {
        self.col_block
    }

    /// The right shift of the circulant.
    #[must_use]
    pub fn shift(&self) -> usize {
        self.shift
    }

    /// The lifted rows without an entry, ascending.
    #[must_use]
    pub fn masked_rows(&self) -> &[usize] {
        &self.masked_rows
    }
}

/// Quasi-cyclic LDPC code structure.
///
/// The lifted matrix has `base_rows · Z` rows and `base_cols · Z` columns and
/// is the GF(2) sum of its [`QcCirculant`]s, which are distinct and
/// non-overlapping. Lifted row `r` is parity check [`Self::row_order`]`[r]` and
/// lifted column `c` is variable [`Self::col_order`]`[c]` of the code; both
/// orders are the identity unless set by [`Self::with_orders`].
#[derive(Clone)]
pub struct QuasiCyclicLdpc {
    base_rows: usize,
    base_cols: usize,
    expansion_factor: usize,
    /// Sorted by row block, column block and shift.
    circulants: Vec<QcCirculant>,
    /// `None` is the identity.
    row_order: Option<Vec<usize>>,
    col_order: Option<Vec<usize>>,
    // Transferred to LdpcCode during construction; equality compares structure.
    pub(super) constructor_profile: Option<FloodingProfile>,
}

impl std::fmt::Debug for QuasiCyclicLdpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuasiCyclicLdpc")
            .field("base_rows", &self.base_rows)
            .field("base_cols", &self.base_cols)
            .field("expansion_factor", &self.expansion_factor)
            .field("circulants", &self.circulants.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for QuasiCyclicLdpc {
    fn eq(&self, other: &Self) -> bool {
        self.base_rows == other.base_rows
            && self.base_cols == other.base_cols
            && self.expansion_factor == other.expansion_factor
            && self.circulants == other.circulants
            && self.row_order == other.row_order
            && self.col_order == other.col_order
    }
}

impl Eq for QuasiCyclicLdpc {}

impl QuasiCyclicLdpc {
    /// Creates the structure of a base matrix whose entries are `-1` for a zero
    /// block or a circulant shift in `0..expansion_factor`.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - Base matrix is empty
    /// - Rows have inconsistent lengths
    /// - Expansion factor is zero
    /// - A shift value is neither -1 nor in range
    pub fn new(base_matrix: Vec<Vec<i32>>, expansion_factor: usize) -> Self {
        assert!(
            !base_matrix.is_empty(),
            "Base matrix must have at least one row"
        );
        assert!(expansion_factor > 0, "Expansion factor must be positive");

        let cols = base_matrix[0].len();
        assert!(
            base_matrix.iter().all(|row| row.len() == cols),
            "All rows in base matrix must have the same length"
        );

        let mut circulants = Vec::new();
        for (base_row, row) in base_matrix.iter().enumerate() {
            for (base_col, &shift) in row.iter().enumerate() {
                if shift == -1 {
                    continue;
                }
                assert!(
                    shift >= 0 && (shift as usize) < expansion_factor,
                    "Shift value {} at position ({},{}) must be -1 or in range [0,{})",
                    shift,
                    base_row,
                    base_col,
                    expansion_factor
                );
                circulants.push(QcCirculant::new(base_row, base_col, shift as usize));
            }
        }
        Self::from_circulants(base_matrix.len(), cols, expansion_factor, circulants)
    }

    /// Creates the structure of a list of circulants, in any order; a block may
    /// hold several circulants of distinct shifts.
    ///
    /// # Panics
    ///
    /// Panics if `base_rows` or `expansion_factor` is zero, a circulant lies
    /// outside the base matrix, a shift or masked row is at least the
    /// expansion factor, or two circulants share a block and shift.
    #[must_use]
    pub fn from_circulants(
        base_rows: usize,
        base_cols: usize,
        expansion_factor: usize,
        mut circulants: Vec<QcCirculant>,
    ) -> Self {
        assert!(base_rows > 0, "Base matrix must have at least one row");
        assert!(expansion_factor > 0, "Expansion factor must be positive");
        for circulant in &circulants {
            assert!(
                circulant.row_block < base_rows && circulant.col_block < base_cols,
                "Circulant block ({},{}) outside the {base_rows}x{base_cols} base matrix",
                circulant.row_block,
                circulant.col_block
            );
            assert!(
                circulant.shift < expansion_factor,
                "Shift value {} at position ({},{}) must be in range [0,{})",
                circulant.shift,
                circulant.row_block,
                circulant.col_block,
                expansion_factor
            );
            assert!(
                circulant
                    .masked_rows
                    .last()
                    .is_none_or(|&row| row < expansion_factor),
                "Masked row out of range [0,{expansion_factor})"
            );
        }
        circulants.sort_unstable();
        assert!(
            circulants.windows(2).all(|pair| {
                (pair[0].row_block, pair[0].col_block, pair[0].shift)
                    != (pair[1].row_block, pair[1].col_block, pair[1].shift)
            }),
            "Two circulants share a block and shift"
        );
        Self {
            base_rows,
            base_cols,
            expansion_factor,
            circulants,
            row_order: None,
            col_order: None,
            constructor_profile: None,
        }
    }

    /// Maps lifted row `r` to parity check `row_order[r]` and lifted column
    /// `c` to variable `col_order[c]`.
    /// A non-identity column order clears standard constructor provenance.
    ///
    /// # Panics
    ///
    /// Panics unless the orders are permutations of the lifted rows and columns.
    #[must_use]
    pub fn with_orders(mut self, row_order: Vec<usize>, col_order: Vec<usize>) -> Self {
        fn normalized(order: Vec<usize>, len: usize, what: &str) -> Option<Vec<usize>> {
            assert_eq!(order.len(), len, "{what} order length");
            let mut seen = vec![false; len];
            for &index in &order {
                assert!(
                    index < len && !std::mem::replace(&mut seen[index], true),
                    "{what} order is not a permutation"
                );
            }
            (!order.iter().enumerate().all(|(i, &index)| i == index)).then_some(order)
        }
        self.row_order = normalized(row_order, self.expanded_rows(), "Row");
        self.col_order = normalized(col_order, self.expanded_cols(), "Column");
        if self.col_order.is_some() {
            self.constructor_profile = None;
        }
        self
    }

    /// Returns the number of rows in the base matrix.
    pub fn base_rows(&self) -> usize {
        self.base_rows
    }

    /// Returns the number of columns in the base matrix.
    pub fn base_cols(&self) -> usize {
        self.base_cols
    }

    /// Returns the expansion factor.
    pub fn expansion_factor(&self) -> usize {
        self.expansion_factor
    }

    /// The circulants, sorted by row block, column block and shift.
    #[must_use]
    pub fn circulants(&self) -> &[QcCirculant] {
        &self.circulants
    }

    /// The parity check of each lifted row, or `None` for the identity.
    #[must_use]
    pub fn row_order(&self) -> Option<&[usize]> {
        self.row_order.as_deref()
    }

    /// The variable of each lifted column, or `None` for the identity.
    #[must_use]
    pub fn col_order(&self) -> Option<&[usize]> {
        self.col_order.as_deref()
    }

    /// The base matrix of shift values, `-1` for a zero block, when the
    /// structure is one; `None` when a block holds several circulants, a
    /// circulant is masked, a shift exceeds `i32::MAX` or an order is not the
    /// identity. Takes O(B) time
    /// for B base-matrix entries.
    #[must_use]
    pub fn base_matrix(&self) -> Option<Vec<Vec<i32>>> {
        if self.row_order.is_some() || self.col_order.is_some() {
            return None;
        }
        let mut matrix = vec![vec![-1i32; self.base_cols]; self.base_rows];
        for circulant in &self.circulants {
            let entry = &mut matrix[circulant.row_block][circulant.col_block];
            if *entry != -1 || !circulant.masked_rows.is_empty() {
                return None;
            }
            *entry = i32::try_from(circulant.shift).ok()?;
        }
        Some(matrix)
    }

    /// Returns the number of rows in the expanded matrix.
    pub fn expanded_rows(&self) -> usize {
        self.base_rows * self.expansion_factor
    }

    /// Returns the number of columns in the expanded matrix.
    pub fn expanded_cols(&self) -> usize {
        self.base_cols * self.expansion_factor
    }

    /// The (check, variable) edges of the lifted matrix under the row and
    /// column orders.
    pub fn to_edges(&self) -> Vec<(usize, usize)> {
        let z = self.expansion_factor;
        let row = |r: usize| self.row_order.as_ref().map_or(r, |order| order[r]);
        let col = |c: usize| self.col_order.as_ref().map_or(c, |order| order[c]);
        let mut edges = Vec::new();
        for circulant in &self.circulants {
            let mut masked = circulant.masked_rows.iter().peekable();
            for i in 0..z {
                if masked.next_if_eq(&&i).is_some() {
                    continue;
                }
                edges.push((
                    row(circulant.row_block * z + i),
                    col(circulant.col_block * z + (i + circulant.shift) % z),
                ));
            }
        }
        edges
    }
}

/// Decoder algorithm selection for LDPC belief propagation.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum DecoderAlgorithm {
    /// Standard min-sum approximation.
    ///
    /// Check-to-variable message:
    /// $$\lambda_{m \to n} = \prod \text{sign} \cdot \min |L_i|$$
    #[default]
    MinSum,
    /// Normalized min-sum: scales the min-sum output by a factor $\alpha \in (0, 1]$.
    ///
    /// # Valid range
    ///
    /// `alpha` must be finite and in `(0.0, 1.0]`.
    NormalizedMinSum(f32),
    /// Offset min-sum: subtracts a non-negative offset $\beta$ from the min magnitude.
    ///
    /// # Valid range
    ///
    /// `beta` must be finite and `>= 0.0`.
    OffsetMinSum(f32),
    /// Exact sum-product algorithm (box-plus).
    ///
    /// Uses $\tanh / \text{atanh}$ computations.
    SumProduct,
}

/// Configuration for the LDPC belief propagation decoder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecoderConfig {
    /// The check-node update algorithm
    algorithm: DecoderAlgorithm,
    /// Whether to stop early when syndrome check passes before max iterations
    early_termination: bool,
}

impl DecoderConfig {
    /// Creates a new decoder configuration; with `early_termination`, decoding
    /// stops at the first iteration whose syndrome check passes.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - `NormalizedMinSum(alpha)` has `alpha` that is not finite or not in `(0.0, 1.0]`
    /// - `OffsetMinSum(beta)` has `beta` that is not finite or is negative
    pub fn new(algorithm: DecoderAlgorithm, early_termination: bool) -> Self {
        match algorithm {
            DecoderAlgorithm::NormalizedMinSum(alpha) => {
                assert!(
                    alpha.is_finite() && alpha > 0.0 && alpha <= 1.0,
                    "NormalizedMinSum alpha must be finite and in (0.0, 1.0], got {}",
                    alpha
                );
            }
            DecoderAlgorithm::OffsetMinSum(beta) => {
                assert!(
                    beta.is_finite() && beta >= 0.0,
                    "OffsetMinSum beta must be finite and >= 0.0, got {}",
                    beta
                );
            }
            _ => {}
        }
        Self {
            algorithm,
            early_termination,
        }
    }

    /// Returns the configured algorithm.
    pub fn algorithm(&self) -> DecoderAlgorithm {
        self.algorithm
    }

    /// Returns whether early termination is enabled.
    pub fn early_termination(&self) -> bool {
        self.early_termination
    }

    /// Returns the stable byte encoding used to identify this decoder configuration.
    ///
    /// Byte 0 is the algorithm tag (`0` min-sum, `1` normalized min-sum, `2`
    /// offset min-sum, `3` sum-product); bytes 1–4 are the algorithm parameter
    /// as little-endian `f32::to_bits()` (`0` for unparameterized algorithms);
    /// byte 5 is `early_termination` (`0` or `1`).
    #[must_use]
    pub fn identity_encoding(&self) -> [u8; 6] {
        let Self {
            algorithm,
            early_termination,
        } = *self;
        let (tag, parameter) = match algorithm {
            DecoderAlgorithm::MinSum => (0, 0),
            DecoderAlgorithm::NormalizedMinSum(alpha) => (1, alpha.to_bits()),
            DecoderAlgorithm::OffsetMinSum(beta) => (2, beta.to_bits()),
            DecoderAlgorithm::SumProduct => (3, 0),
        };
        let parameter = parameter.to_le_bytes();
        [
            tag,
            parameter[0],
            parameter[1],
            parameter[2],
            parameter[3],
            u8::from(early_termination),
        ]
    }
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            algorithm: DecoderAlgorithm::MinSum,
            early_termination: true,
        }
    }
}

fn sum_product_check_row(
    mut input: impl FnMut(usize) -> Llr,
    outputs: &mut [Llr],
    scratch: &mut [(f32, f32)],
) {
    if outputs.len() <= 1 {
        outputs.fill(Llr::zero());
        return;
    }

    // Exclude the current edge without dividing by its factor, which can
    // be zero even when the product of the other factors is nonzero.
    let scratch = &mut scratch[..outputs.len()];
    let mut prefix = 1.0;
    for (edge, slot) in scratch.iter_mut().enumerate() {
        let factor = input(edge).tanh_half();
        *slot = (prefix, factor);
        prefix *= factor;
    }

    let mut suffix = 1.0;
    for (&(prefix, factor), output) in scratch.iter().zip(outputs).rev() {
        *output = Llr::from_tanh_product(prefix * suffix);
        suffix *= factor;
    }
}

/// Belief propagation decoder for LDPC codes.
///
/// Implements the sum-product algorithm (SPA) and min-sum approximations
/// for iterative soft-decision decoding, with configurable algorithm variants
/// and optional early termination.
///
/// # Decoding Algorithm
///
/// The decoder maintains two types of messages:
/// - **Check-to-variable**: $\lambda_{m \to n}$ from check $m$ to variable $n$
/// - **Variable-to-check**: $\mu_{n \to m}$ from variable $n$ to check $m$
///
/// ## Update Rules (Sum-Product Algorithm)
///
/// Check-to-variable update:
/// $$
/// \lambda_{m \to n} = 2 \cdot \text{atanh}\left(\prod_{n' \in N(m) \setminus n} \tanh\left(\frac{\mu_{n' \to m}}{2}\right)\right)
/// $$
///
/// The decoder accumulates the factors before the output edge in forward
/// check order and those after it in reverse order, starting each `f32`
/// product at one. It multiplies these products and applies the clamp and
/// inverse transform of [`Llr::boxplus_n`]. Finite inputs give finite check
/// messages even at zero or saturation. A degree-one check sends zero.
/// Rounding can differ from a single left-to-right product and can change
/// decisions and stopping iterations near a decision boundary.
///
/// Variable-to-check update:
/// $$
/// \mu_{n \to m} = L_n + \sum_{m' \in M(n) \setminus m} \lambda_{m' \to n}
/// $$
///
/// where $L_n$ is the channel LLR for variable node $n$.
pub struct LdpcDecoder {
    code: LdpcCode,
    /// The canonical edge indexing both node updates and the syndrome read.
    layout: EdgeLayout,
    /// Current variable node beliefs (posterior LLRs)
    beliefs: Vec<Llr>,
    /// Check-to-variable messages, one entry per canonical edge.
    check_to_var: Vec<Llr>,
    /// Variable-to-check messages, one entry per canonical edge.
    var_to_check: Vec<Llr>,
    /// Exclusive prefix product and tanh factor for each edge of one check.
    sum_product_scratch: Vec<(f32, f32)>,
    /// Hard decisions of the current beliefs, reused by the syndrome check.
    hard_bits: Vec<bool>,
    /// Number of iterations in last decode
    last_iterations: usize,
    config: DecoderConfig,
}

impl std::fmt::Debug for LdpcDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LdpcDecoder")
            .field("code", &self.code)
            .field("config", &self.config)
            .field("last_iterations", &self.last_iterations)
            .finish_non_exhaustive()
    }
}

impl LdpcDecoder {
    /// Creates a new LDPC decoder for the given code with default configuration:
    /// [`DecoderAlgorithm::MinSum`] with early termination enabled.
    pub fn new(code: LdpcCode) -> Self {
        Self::with_config(code, DecoderConfig::default())
    }

    pub(super) fn code(&self) -> &LdpcCode {
        &self.code
    }

    /// Creates a new LDPC decoder with the given configuration.
    pub fn with_config(code: LdpcCode, config: DecoderConfig) -> Self {
        let n = code.n();
        let layout = EdgeLayout::from_parity_check(code.tanner_matrix());
        let edges = layout.edges();
        let sum_product_scratch = match config.algorithm {
            DecoderAlgorithm::SumProduct => vec![(0.0, 0.0); layout.max_check_degree()],
            _ => Vec::new(),
        };

        Self {
            code,
            layout,
            beliefs: vec![Llr::zero(); n],
            check_to_var: vec![Llr::zero(); edges],
            var_to_check: vec![Llr::zero(); edges],
            sum_product_scratch,
            hard_bits: vec![false; n],
            last_iterations: 0,
            config,
        }
    }

    /// The canonical edge indexing this decoder passes messages over.
    #[inline]
    #[must_use]
    pub fn edge_layout(&self) -> &EdgeLayout {
        &self.layout
    }

    /// Returns the current posterior LLR for each variable node.
    ///
    /// The returned slice has exactly [`LdpcCode::n`] entries and is read-only;
    /// it does not expose the decoder's message-passing state for mutation.
    /// A newly constructed decoder and a decoder after [`IterativeSoftDecoder::reset`]
    /// return zero beliefs. After a mutable decode, the slice contains the beliefs from
    /// the final BP iteration, including when the final hard word fails its
    /// syndrome check, so callers can use it for immediate post-processing.
    /// After a decode with a cap of zero they equal the frame's channel LLRs.
    pub fn posterior_llrs(&self) -> &[Llr] {
        &self.beliefs
    }

    fn check_node_update_spa(&mut self) {
        for check in 0..self.layout.m() {
            let range = self.layout.check_range(check);
            let inputs = &self.var_to_check[range.clone()];
            sum_product_check_row(
                |edge| inputs[edge],
                &mut self.check_to_var[range],
                &mut self.sum_product_scratch,
            );
        }
    }

    /// Performs a check node update of the min-sum family.
    ///
    /// Every check writes all of its outgoing messages through
    /// [`min_sum_check_row`], whose numerical contract holds whatever the
    /// `simd` cargo feature and the host's SIMD capabilities are; the update
    /// does not go through the AVX2 kernel of `Llr::boxplus_minsum_n`.
    fn check_node_update_min_sum(&mut self, rule: MinSumRule) {
        for check in 0..self.layout.m() {
            let range = self.layout.check_range(check);
            min_sum_check_row(
                rule,
                &self.var_to_check[range.clone()],
                &mut self.check_to_var[range],
            );
        }
    }

    fn check_node_update(&mut self) {
        match self.config.algorithm.min_sum_rule() {
            Some(rule) => self.check_node_update_min_sum(rule),
            None => self.check_node_update_spa(),
        }
    }

    /// Performs variable node update.
    ///
    /// Updates beliefs and variable-to-check messages. A variable's edges are
    /// its canonical layout slots, so both passes read the incoming messages in
    /// the parity-check matrix's column order without a neighbour search.
    fn variable_node_update(&mut self, channel_llrs: &[Llr]) {
        let slots = self.layout.var_edge_to_check_edge();
        for (var, &channel_llr) in channel_llrs.iter().enumerate().take(self.code.n()) {
            let range = self.layout.var_range(var);

            let mut belief = channel_llr;
            for slot in range.clone() {
                let edge = slots[slot] as usize;
                belief = Llr::new(belief.value() + self.check_to_var[edge].value());
            }
            self.beliefs[var] = belief;

            for slot in range {
                // Message = belief - incoming message from this check
                let edge = slots[slot] as usize;
                let incoming = self.check_to_var[edge];
                self.var_to_check[edge] = Llr::new(belief.value() - incoming.value());
            }
        }
    }

    /// Whether the hard decisions of the current beliefs satisfy every check.
    ///
    /// This is the predicate [`LdpcCode::is_valid_codeword`] computes for the
    /// hard-decided beliefs, evaluated over the canonical layout: each check's
    /// parity is the exclusive or of its edges' decisions, and the scan stops at
    /// the first unsatisfied check. Neither the hard-decision word nor the
    /// syndrome is materialised.
    fn syndrome_passes(&mut self) -> bool {
        for (bit, belief) in self.hard_bits.iter_mut().zip(self.beliefs.iter()) {
            *bit = belief.hard_decision();
        }
        let edge_var = self.layout.check_edge_var();
        for check in 0..self.layout.m() {
            let mut parity = false;
            for edge in self.layout.check_range(check) {
                parity ^= self.hard_bits[edge_var[edge] as usize];
            }
            if parity {
                return false;
            }
        }
        true
    }

    /// Runs iterative BP and returns the full decoded codeword (all n bits).
    ///
    /// Unlike [`IterativeSoftDecoder::decode_iterative`] which extracts k
    /// message bits from systematic positions, this returns the hard-decided
    /// codeword at all n positions. Useful when the caller knows the
    /// systematic column mapping (e.g., 5G NR rate-matched codes that use
    /// natural column ordering per `docs/reference/standards-conformance.md`).
    ///
    /// The cap of zero behaves as in [`LdpcDecoder::decode_codeword_into`].
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len()` differs from the code's `n`.
    pub fn decode_to_codeword(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
        let mut codeword = BitVec::with_capacity(self.code.n());
        let outcome = self.decode_codeword_into(llrs, max_iterations, &mut codeword);
        DecoderResult::new(
            codeword,
            outcome.iterations,
            outcome.converged,
            outcome.syndrome_check_passed,
        )
    }

    /// Runs iterative BP and writes the decoded codeword into `codeword`.
    ///
    /// This is the allocation-free entry point: with a decoder that has already
    /// decoded once and a `codeword` buffer that already holds `n` bits of
    /// storage, a call performs no heap allocation at all. Message storage,
    /// the check-update scratch buffer and the syndrome's hard-decision buffer
    /// are all sized at construction from the code's edge layout, and the
    /// syndrome is evaluated without materialising a hard-decision word.
    /// [`LdpcDecoder::decode_to_codeword`] and
    /// [`IterativeSoftDecoder::decode_iterative`] delegate here and allocate
    /// only the vectors they return.
    ///
    /// `codeword` is overwritten with all `n` hard-decided codeword bits; its
    /// previous contents and length are discarded and its capacity is kept.
    ///
    /// With `max_iterations == 0` no iteration runs: the posterior equals the
    /// channel LLRs, the codeword is their hard decision, `iterations` is 0, and
    /// `converged` equals the syndrome test of that word.
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len()` differs from the code's `n`.
    ///
    /// # Complexity
    ///
    /// An iteration takes linear time in the number of nodes and edges.
    /// A sum-product check of degree `d_c >= 2` reads each input once and
    /// evaluates `d_c` hyperbolic tangents and `d_c` inverse hyperbolic
    /// tangents in two passes. The checks reuse space linear in the maximum
    /// check degree.
    pub fn decode_codeword_into(
        &mut self,
        llrs: &[Llr],
        max_iterations: usize,
        codeword: &mut BitVec,
    ) -> DecodeIntoResult {
        assert_eq!(llrs.len(), self.code.n(), "LLR length must equal n");

        // Reset all messages: check-to-variable to zero, and every
        // variable-to-check message on an edge to that edge's channel LLR.
        self.check_to_var.fill(Llr::zero());
        let edge_var = self.layout.check_edge_var();
        for (message, &var) in self.var_to_check.iter_mut().zip(edge_var.iter()) {
            *message = llrs[var as usize];
        }
        // The first iteration overwrites every belief; only a zero cap reads them.
        if max_iterations == 0 {
            self.beliefs.copy_from_slice(llrs);
        }

        let mut iterations = 0;
        let mut converged = false;
        let early_termination = self.config.early_termination;

        for iter in 0..max_iterations {
            iterations = iter + 1;
            self.check_node_update();
            self.variable_node_update(llrs);

            if early_termination && self.syndrome_passes() {
                converged = true;
                break;
            }
        }

        self.last_iterations = iterations;
        let syndrome_check_passed = self.syndrome_passes();
        if !early_termination || max_iterations == 0 {
            converged = syndrome_check_passed;
        }

        // `syndrome_passes` leaves the current hard decisions in the reused
        // buffer, so the codeword is written from it without a second pass
        // over the beliefs.
        codeword.clear();
        for &bit in &self.hard_bits {
            codeword.push_bit(bit);
        }

        DecodeIntoResult {
            iterations,
            converged,
            syndrome_check_passed,
            queries: None,
        }
    }
}

impl SoftDecoder for LdpcDecoder {
    fn soft_decoded_message(&self, decoded: BitVec) -> BitVec {
        self.code.message_from_codeword(&decoded)
    }

    fn k(&self) -> usize {
        self.code.k()
    }

    fn n(&self) -> usize {
        self.code.n()
    }

    /// Runs belief propagation with the configured algorithm and termination
    /// rule up to [`super::SOFT_DECODE_MAX_ITERATIONS`], returning all `n`
    /// codeword bits.
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len() != n`.
    ///
    /// # Complexity
    ///
    /// Allocates a fresh decoder workspace and the returned word per call.
    /// The receiver retains its posterior and last-iteration count.
    /// Setup takes O(n + m + E) time and storage for E edges. Iteration cost
    /// is as in [`Self::decode_codeword_into`]. Reuse a mutable decoder
    /// through that method to retain its workspace.
    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode_soft_with_result(llrs).decoded_bits
    }

    fn soft_decoded_len(&self) -> usize {
        self.n()
    }

    /// Returns [`Self::decode_soft`]'s BP result, including its iteration
    /// count and final syndrome check. Both methods allocate the same workspace.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        assert_eq!(llrs.len(), self.n(), "LLR length must equal n");
        Self::with_config(self.code.clone(), self.config)
            .decode_to_codeword(llrs, super::SOFT_DECODE_MAX_ITERATIONS)
    }
}

impl IterativeSoftDecoder for LdpcDecoder {
    /// The cap of zero behaves as in [`LdpcDecoder::decode_codeword_into`].
    fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
        let mut decoded_codeword = BitVec::with_capacity(self.code.n());
        let outcome = self.decode_codeword_into(llrs, max_iterations, &mut decoded_codeword);
        let DecodeIntoResult {
            iterations,
            converged,
            syndrome_check_passed: syndrome_passed,
            queries: _,
        } = outcome;

        let message = self.code.message_from_codeword(&decoded_codeword);

        DecoderResult::new(message, iterations, converged, syndrome_passed)
    }

    fn last_iteration_count(&self) -> usize {
        self.last_iterations
    }

    fn reset(&mut self) {
        self.check_to_var.fill(Llr::zero());
        self.var_to_check.fill(Llr::zero());
        self.beliefs.fill(Llr::zero());
        self.hard_bits.fill(false);
        self.last_iterations = 0;
    }
}

/// Prepared encoder of one parity-check matrix, chosen once per code.
#[derive(Clone, Debug)]
struct EncoderImpl {
    /// Fingerprint of the parity-check matrix it encodes.
    fingerprint: CodeFingerprint,
    kind: EncoderKind,
}

#[derive(Clone)]
enum EncoderKind {
    /// Staircase accumulator for dual-diagonal IRA codes (e.g. DVB-T2).
    /// O(edges) construction and encoding; no matrix densification.
    Ira(Arc<crate::ldpc::encoding::IraEncoder>),
    /// RREF-based encoder, used when the parity region is not dual-diagonal.
    Ru(Arc<RuEncodingMatrices>),
}

impl std::fmt::Debug for EncoderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ira(_) => "EncoderKind::Ira",
            Self::Ru(_) => "EncoderKind::Ru",
        })
    }
}

/// The shared fallible builder: the IRA staircase accumulator when the parity
/// region is dual-diagonal, else RREF preprocessing.
fn build_encoder(code: &LdpcCode) -> Result<EncoderImpl, PreprocessError> {
    let h = code.tanner_matrix();
    let k = code.k();
    let kind = if code.m + k == code.n && crate::ldpc::encoding::ira::has_dual_diagonal_parity(h, k)
    {
        EncoderKind::Ira(Arc::new(crate::ldpc::encoding::IraEncoder::new(h, k)))
    } else {
        EncoderKind::Ru(Arc::new(RuEncodingMatrices::preprocess(h)?))
    };
    Ok(EncoderImpl {
        fingerprint: code.fingerprint,
        kind,
    })
}

/// Failure of LDPC batch encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LdpcEncodeError {
    /// A message, codeword or batch failed generic validation.
    Code(CodeError),
    /// Encoder preparation of the parity-check matrix failed.
    Preprocess(PreprocessError),
    /// A workspace was prepared for a parity-check matrix of other content.
    WorkspaceMismatch {
        /// Fingerprint of the encoding code.
        expected_stamp: CodeFingerprint,
        /// Fingerprint carried by the workspace.
        actual_stamp: CodeFingerprint,
    },
}

impl std::fmt::Display for LdpcEncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(error) => write!(f, "LDPC encoding rejected its buffers: {error}"),
            Self::Preprocess(error) => write!(f, "LDPC encoder preparation failed: {error}"),
            Self::WorkspaceMismatch {
                expected_stamp,
                actual_stamp,
            } => write!(
                f,
                "LDPC encode workspace stamp {actual_stamp:#018x} differs from the code's \
                 {expected_stamp:#018x}"
            ),
        }
    }
}

impl std::error::Error for LdpcEncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Code(error) => Some(error),
            Self::Preprocess(error) => Some(error),
            Self::WorkspaceMismatch { .. } => None,
        }
    }
}

impl From<CodeError> for LdpcEncodeError {
    fn from(error: CodeError) -> Self {
        Self::Code(error)
    }
}

impl From<PreprocessError> for LdpcEncodeError {
    fn from(error: PreprocessError) -> Self {
        Self::Preprocess(error)
    }
}

/// Batch-encoding scratch of an [`LdpcCode`]: the code's shared preparation
/// and worker-local scratch.
///
/// Compatible with every code of equal parity-check content, however it was
/// built. IRA scratch is the syndrome and accumulated parity, `m` bits each;
/// RREF scratch is an [`RuEncodeWorkspace`].
#[derive(Clone)]
pub struct LdpcEncodeWorkspace {
    fingerprint: CodeFingerprint,
    scratch: LdpcScratch,
}

#[derive(Clone)]
enum LdpcScratch {
    Ira {
        encoder: Arc<crate::ldpc::encoding::IraEncoder>,
        syndrome: BitVec,
        parity: BitVec,
    },
    Ru {
        matrices: Arc<RuEncodingMatrices>,
        workspace: RuEncodeWorkspace,
    },
}

impl std::fmt::Debug for LdpcEncodeWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut fields = f.debug_struct("LdpcEncodeWorkspace");
        fields.field("fingerprint", &self.fingerprint);
        match &self.scratch {
            LdpcScratch::Ira { syndrome, .. } => fields.field("ira_scratch_bits", &syndrome.len()),
            LdpcScratch::Ru { workspace, .. } => fields.field("ru", workspace),
        };
        fields.finish()
    }
}

impl LdpcEncodeWorkspace {
    /// The RREF scratch, to configure its backend; `None` on the IRA path.
    pub fn ru_workspace_mut(&mut self) -> Option<&mut RuEncodeWorkspace> {
        match &mut self.scratch {
            LdpcScratch::Ira { .. } => None,
            LdpcScratch::Ru { workspace, .. } => Some(workspace),
        }
    }
}

impl LdpcCode {
    /// The preparation shared by this code and its clones, built on first use
    /// by [`build_encoder`].
    fn prepared_encoder(&self) -> Result<&EncoderImpl, PreprocessError> {
        self.prepared_encoder
            .get_or_init(|| build_encoder(self))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Worker workspaces over one preparation; RREF workers share one backend.
    fn workspaces_from(
        prepared: &EncoderImpl,
        m: usize,
        workers: NonZeroUsize,
    ) -> Result<Vec<LdpcEncodeWorkspace>, LdpcEncodeError> {
        let scratch: Vec<LdpcScratch> = match &prepared.kind {
            EncoderKind::Ira(encoder) => (0..workers.get())
                .map(|_| LdpcScratch::Ira {
                    encoder: encoder.clone(),
                    syndrome: BitVec::zeros(m),
                    parity: BitVec::zeros(m),
                })
                .collect(),
            EncoderKind::Ru(matrices) => matrices
                .encode_workspaces(workers)?
                .into_iter()
                .map(|workspace| LdpcScratch::Ru {
                    matrices: matrices.clone(),
                    workspace,
                })
                .collect(),
        };
        Ok(scratch
            .into_iter()
            .map(|scratch| LdpcEncodeWorkspace {
                fingerprint: prepared.fingerprint,
                scratch,
            })
            .collect())
    }
}

impl BlockCode for LdpcCode {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Fp<2> {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        LdpcCode::k(self)
    }

    fn n(&self) -> usize {
        self.n
    }
}

/// Batch encoding equal to [`LdpcEncoder`]'s scalar encoding, in its layout.
///
/// Construction stamps the content of H in O(m + nnz(H)). Preparation runs
/// once per code and is shared by its clones and by every workspace: O(nnz(H))
/// for the IRA accumulator or O(m·n·min(m, n)) for RREF row reduction. A
/// workspace accepts any code of equal parity-check content, which encodes
/// with the workspace's preparation and never prepares itself. Validation
/// costs O(b) for `b` messages.
/// IRA encodes O(nnz(H) + n) per message with O(m) scratch bits and `_into`
/// allocates nothing; RREF encoding is that of [`RuEncodingMatrices`]'
/// [`BatchEncoder`] implementation, whose backend allocates parity storage.
impl BatchEncoder for LdpcCode {
    type EncodeWorkspace = LdpcEncodeWorkspace;
    type EncodeError = LdpcEncodeError;

    fn encode_workspace(&self) -> Result<LdpcEncodeWorkspace, LdpcEncodeError> {
        self.encode_workspaces(NonZeroUsize::MIN)
            .map(|mut workers| workers.remove(0))
    }

    /// Prepares the code once, then `workers` scratch sets sharing it.
    fn encode_workspaces(
        &self,
        workers: NonZeroUsize,
    ) -> Result<Vec<LdpcEncodeWorkspace>, LdpcEncodeError> {
        let prepared = self.prepared_encoder()?;
        Self::workspaces_from(prepared, self.m, workers)
    }

    /// Compares the workspace's fingerprint with the code's, without preparing the
    /// code, then encodes with the workspace's preparation.
    ///
    /// # Errors
    ///
    /// [`LdpcEncodeError::WorkspaceMismatch`] for scratch of other content and
    /// [`LdpcEncodeError::Code`] for mismatched counts or lengths.
    fn encode_batch_into(
        &self,
        messages: &[BitVec],
        workspace: &mut LdpcEncodeWorkspace,
        codewords: &mut [BitVec],
    ) -> Result<(), LdpcEncodeError> {
        let expected = self.fingerprint;
        if workspace.fingerprint != expected {
            return Err(LdpcEncodeError::WorkspaceMismatch {
                expected_stamp: expected,
                actual_stamp: workspace.fingerprint,
            });
        }
        validate_batch(self, messages, codewords)?;
        match &mut workspace.scratch {
            LdpcScratch::Ira {
                encoder,
                syndrome,
                parity,
            } => {
                for (message, codeword) in messages.iter().zip(codewords) {
                    encoder.encode_with(message, syndrome, parity, codeword);
                }
                Ok(())
            }
            LdpcScratch::Ru {
                matrices,
                workspace,
            } => Ok(matrices.encode_batch_into(messages, workspace, codewords)?),
        }
    }
}

/// LDPC encoder for systematic encoding.
///
/// For DVB-T2 LDPC codes (and any code whose parity-check matrix has
/// systematic columns `0..k` and a dual-diagonal parity region), construction
/// uses the linear-time IRA staircase accumulator in O(nnz), with no matrix
/// densification and no RREF. Any other code uses the RREF-based
/// preprocessing of [`RuEncodingMatrices`].
///
/// The codeword carries the message, in order, at the columns that
/// right-to-left pivoting of H leaves without a pivot: columns `0..k` when the
/// last `m` columns of H are linearly independent.
/// [`LdpcCode::systematic_positions`] gives those positions, and
/// [`LdpcDecoder`]'s `decode_iterative` returns the bits at them.
///
/// The encoder seeds its code's shared preparation, so batch encoding through
/// [`BatchEncoder`] on the encoder or any clone of its code reuses it.
///
/// # Examples
///
/// ```
/// use gf2_coding::ldpc::{LdpcCode, LdpcEncoder};
/// use gf2_coding::traits::block::BatchEncoder;
/// use gf2_coding::CodeRate;
/// use gf2_core::BitVec;
///
/// let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
/// let encoder = LdpcEncoder::new(code.clone())?;
///
/// let messages = vec![BitVec::zeros(code.k()); 4];
/// let mut workspace = encoder.encode_workspace()?;
/// let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
/// encoder.encode_batch_into(&messages, &mut workspace, &mut codewords)?;
///
/// assert!(codewords.iter().all(|codeword| code.is_valid_codeword(codeword)));
/// # Ok::<(), gf2_coding::ldpc::LdpcEncodeError>(())
/// ```
#[derive(Clone, Debug)]
pub struct LdpcEncoder {
    code: LdpcCode,
    impl_: EncoderImpl,
}

impl LdpcEncoder {
    /// Returns `true` when this encoder uses the IRA staircase accumulator.
    pub fn is_ira(&self) -> bool {
        matches!(self.impl_.kind, EncoderKind::Ira(_))
    }

    /// Creates an encoder: the IRA staircase accumulator, constructed in
    /// O(nnz), when the parity region is dual-diagonal, and RREF
    /// preprocessing in O(m·n·min(m, n)) otherwise. A code whose preparation
    /// already ran, directly or through a clone, reuses it.
    ///
    /// # Errors
    ///
    /// [`LdpcEncodeError::Preprocess`] when RREF preprocessing rejects H.
    pub fn new(code: LdpcCode) -> Result<Self, LdpcEncodeError> {
        let impl_ = code.prepared_encoder()?.clone();
        Ok(Self { code, impl_ })
    }
}

impl BlockEncoder for LdpcEncoder {
    fn encode_into(&self, message: &BitVec, codeword: &mut BitVec) -> Result<(), CodeError> {
        validate_length(self.k(), message.len())?;
        validate_length(self.n(), codeword.len())?;
        match &self.impl_.kind {
            EncoderKind::Ira(ira) => ira.encode_scalar_into(message, codeword),
            EncoderKind::Ru(ru) => ru.encode_scalar_into(message, codeword),
        }
        Ok(())
    }
}

impl BlockCode for LdpcEncoder {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Fp<2> {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        self.code.k()
    }

    fn n(&self) -> usize {
        self.code.n()
    }
}

impl LdpcEncoder {
    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }
}

/// Batch encoding of the encoder's code, as [`LdpcCode`]'s [`BatchEncoder`]
/// implementation; the encoder's preparation is the code's shared one.
impl BatchEncoder for LdpcEncoder {
    type EncodeWorkspace = LdpcEncodeWorkspace;
    type EncodeError = LdpcEncodeError;

    fn encode_workspace(&self) -> Result<LdpcEncodeWorkspace, LdpcEncodeError> {
        self.code.encode_workspace()
    }

    /// Builds `workers` scratch sets over the encoder's preparation.
    fn encode_workspaces(
        &self,
        workers: NonZeroUsize,
    ) -> Result<Vec<LdpcEncodeWorkspace>, LdpcEncodeError> {
        LdpcCode::workspaces_from(&self.impl_, self.code.m, workers)
    }

    /// # Errors
    ///
    /// As [`LdpcCode`]'s [`BatchEncoder::encode_batch_into`].
    fn encode_batch_into(
        &self,
        messages: &[BitVec],
        workspace: &mut LdpcEncodeWorkspace,
        codewords: &mut [BitVec],
    ) -> Result<(), LdpcEncodeError> {
        self.code.encode_batch_into(messages, workspace, codewords)
    }
}

#[cfg(test)]
mod decoder_tests {
    use super::*;
    use crate::test_support::pooled_decode;
    use crate::traits::block::BlockEncoder;

    #[test]
    fn test_decoder_creation() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2)];
        let code = LdpcCode::from_edges(2, 3, &edges);
        let decoder = LdpcDecoder::new(code);

        assert_eq!(decoder.last_iteration_count(), 0);
    }

    #[test]
    fn test_posterior_llrs_pre_decode_and_after_reset() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let mut decoder = LdpcDecoder::new(code.clone());

        let initial_beliefs: &[Llr] = decoder.posterior_llrs();
        assert_eq!(initial_beliefs.len(), code.n());
        assert!(initial_beliefs.iter().all(|belief| belief.value() == 0.0));

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        decoder.decode_to_codeword(&llrs, 10);
        assert!(decoder
            .posterior_llrs()
            .iter()
            .any(|belief| belief.value() != 0.0));

        decoder.reset();

        assert!(decoder
            .posterior_llrs()
            .iter()
            .all(|belief| belief.value() == 0.0));
    }

    #[test]
    fn test_posterior_llrs_match_decode_to_codeword_hard_word() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2)];
        let code = LdpcCode::from_edges(2, 3, &edges);
        let mut decoder = LdpcDecoder::new(code.clone());
        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];

        let result = decoder.decode_to_codeword(&llrs, 10);

        assert!(result.converged);
        assert!(result.syndrome_check_passed);
        assert_eq!(decoder.posterior_llrs().len(), code.n());
        for (index, posterior) in decoder.posterior_llrs().iter().enumerate() {
            assert_eq!(
                posterior.hard_decision(),
                result.decoded_bits.get(index),
                "posterior hard decision differs at variable {index}"
            );
        }
    }

    #[test]
    fn test_posterior_llrs_match_failed_iterative_decode() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2)];
        let code = LdpcCode::from_edges(2, 3, &edges);
        let mut decoder = LdpcDecoder::new(code.clone());
        let llrs = vec![Llr::new(10.0), Llr::new(-2.0), Llr::new(1.0)];

        let result = decoder.decode_iterative(&llrs, 1);

        assert!(!result.syndrome_check_passed);
        let mut codeword_decoder = LdpcDecoder::new(code.clone());
        let codeword_result = codeword_decoder.decode_to_codeword(&llrs, 1);
        assert!(!codeword_result.syndrome_check_passed);
        assert_eq!(decoder.posterior_llrs().len(), code.n());
        for (index, posterior) in decoder.posterior_llrs().iter().enumerate() {
            assert_eq!(
                posterior.hard_decision(),
                codeword_result.decoded_bits.get(index),
                "posterior hard decision differs at variable {index}"
            );
        }

        let posterior_for_post_processing = decoder.posterior_llrs().to_vec();
        assert!(posterior_for_post_processing
            .iter()
            .any(|belief| belief.value() != 0.0));
        assert_eq!(decoder.posterior_llrs(), posterior_for_post_processing);
    }

    #[test]
    fn test_posterior_llrs_preserved_after_failed_codeword_decode() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2)];
        let code = LdpcCode::from_edges(2, 3, &edges);
        let mut decoder = LdpcDecoder::new(code.clone());
        let llrs = vec![Llr::new(10.0), Llr::new(-2.0), Llr::new(1.0)];

        let result = decoder.decode_to_codeword(&llrs, 1);

        assert!(!result.syndrome_check_passed);
        let posterior = decoder.posterior_llrs().to_vec();
        assert_eq!(posterior.len(), code.n());
        assert_eq!(
            posterior
                .iter()
                .map(|llr| llr.hard_decision())
                .collect::<Vec<_>>(),
            (0..code.n())
                .map(|index| result.decoded_bits.get(index))
                .collect::<Vec<_>>()
        );
        assert!(posterior.iter().any(|llr| llr.value() != 0.0));
        assert_eq!(decoder.posterior_llrs(), posterior);
    }

    #[test]
    fn test_trivial_decode_no_errors() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let mut decoder = LdpcDecoder::new(code);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];

        let result = decoder.decode_iterative(&llrs, 10);

        assert!(result.converged);
        assert!(result.syndrome_check_passed);
        assert_eq!(result.decoded_bits.count_ones(), 0);
        assert!(result.iterations <= 2);
    }

    #[test]
    fn test_decode_with_single_error() {
        // Single parity check code [3,2]
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let mut decoder = LdpcDecoder::new(code);

        // Two strong 1s, one weak 0 → should decode to [1, 1, 0] (even parity)
        let llrs = vec![Llr::new(-5.0), Llr::new(-5.0), Llr::new(2.0)];

        let result = decoder.decode_iterative(&llrs, 20);

        if result.converged {
            assert!(result.syndrome_check_passed);
            assert_eq!(result.decoded_bits.count_ones(), 2);
        }
    }

    /// Decodes `llrs` at a cap of zero and checks every result field against
    /// values computed from the frame and the check list alone.
    fn assert_zero_cap_decode(decoder: &mut LdpcDecoder, checks: &[&[usize]], llrs: &[Llr]) {
        let mut codeword = BitVec::new();
        let outcome = decoder.decode_codeword_into(llrs, 0, &mut codeword);

        let posterior: Vec<u32> = decoder
            .posterior_llrs()
            .iter()
            .map(|l| l.value().to_bits())
            .collect();
        let channel: Vec<u32> = llrs.iter().map(|l| l.value().to_bits()).collect();
        assert_eq!(posterior, channel);

        let hard: Vec<bool> = llrs.iter().map(|l| l.value() < 0.0).collect();
        assert_eq!(codeword.len(), hard.len());
        for (i, &bit) in hard.iter().enumerate() {
            assert_eq!(codeword.get(i), bit, "codeword bit {i}");
        }

        let syndrome_ok = checks
            .iter()
            .all(|vars| vars.iter().filter(|&&v| hard[v]).count() % 2 == 0);
        assert_eq!(outcome.syndrome_check_passed, syndrome_ok);
        assert_eq!(outcome.converged, syndrome_ok);
        assert_eq!(outcome.iterations, 0);
        assert_eq!(decoder.last_iteration_count(), 0);
    }

    #[test]
    fn test_zero_cap_results_depend_only_on_the_frame() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2)];
        let checks: [&[usize]; 2] = [&[0, 1], &[1, 2]];
        let code = LdpcCode::from_edges(2, 3, &edges);
        let llr = |v: [f32; 3]| v.map(Llr::new).to_vec();
        let frames = [
            llr([3.0, 2.0, 1.0]),    // hard word 000: satisfies both checks
            llr([-3.0, 2.0, 1.0]),   // hard word 100: violates check 0
            llr([-0.5, -7.25, 4.0]), // hard word 110: violates check 1
        ];

        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 1]] {
            let mut decoder = LdpcDecoder::new(code.clone());
            for &f in &order {
                assert_zero_cap_decode(&mut decoder, &checks, &frames[f]);
            }
        }

        for f in 0..frames.len() {
            let mut decoder = LdpcDecoder::new(code.clone());
            for g in 0..frames.len() {
                decoder.decode_to_codeword(&frames[g], 5);
                assert_zero_cap_decode(&mut decoder, &checks, &frames[f]);
            }
        }
    }

    #[test]
    fn test_consecutive_decodes_no_state_leakage() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let mut decoder = LdpcDecoder::new(code);

        let llrs1 = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result1 = decoder.decode_iterative(&llrs1, 10);
        assert!(result1.converged);
        assert!(result1.syndrome_check_passed);
        assert_eq!(result1.decoded_bits.count_ones(), 0);

        let llrs2 = vec![Llr::new(-10.0), Llr::new(-10.0), Llr::new(10.0)];
        let result2 = decoder.decode_iterative(&llrs2, 10);
        assert!(result2.converged);
        assert!(result2.syndrome_check_passed);
        assert_eq!(result2.decoded_bits.count_ones(), 2);

        let result3 = decoder.decode_iterative(&llrs1, 10);
        assert!(result3.converged);
        assert!(result3.syndrome_check_passed);
        assert_eq!(result3.decoded_bits.count_ones(), 0);
    }

    #[test]
    fn test_decoder_reset_clears_state() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let mut decoder = LdpcDecoder::new(code);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result1 = decoder.decode_iterative(&llrs, 10);
        assert!(result1.iterations > 0);

        decoder.reset();
        assert_eq!(decoder.last_iteration_count(), 0);

        let result2 = decoder.decode_iterative(&llrs, 10);
        assert!(result2.converged);
        assert_eq!(result2.decoded_bits.count_ones(), 0);
    }

    #[test]
    fn test_encoder_batch_processing() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let encoder = LdpcEncoder::new(code.clone()).unwrap();

        let messages: Vec<BitVec> = vec![
            BitVec::from_bytes_le(&[0b00]),
            BitVec::from_bytes_le(&[0b01]),
            BitVec::from_bytes_le(&[0b10]),
            BitVec::from_bytes_le(&[0b11]),
        ]
        .into_iter()
        .map(|bv| {
            let mut msg = BitVec::with_capacity(2);
            msg.push_bit(bv.get(0));
            msg.push_bit(bv.get(1));
            msg
        })
        .collect();

        let codewords = encoder.encode_batch(&messages).unwrap();

        let expected: Vec<BitVec> = messages
            .iter()
            .map(|msg| encoder.encode(msg).unwrap())
            .collect();
        assert_eq!(codewords, expected);
    }

    #[test]
    fn test_decoder_batch_processing() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);

        let llr_blocks: Vec<Vec<Llr>> = vec![
            vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)], // [0,0,0]
            vec![Llr::new(-10.0), Llr::new(-10.0), Llr::new(10.0)], // [1,1,0]
            vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)], // [0,0,0]
        ];

        let results = pooled_decode(&code, &llr_blocks, 10);

        let mut single = LdpcDecoder::new(code.clone());
        for (llrs, result) in llr_blocks.iter().zip(&results) {
            assert_eq!(result, &single.decode_iterative(llrs, 10));
        }
        assert_eq!(results.len(), 3);
        assert!(results[0].converged);
        assert_eq!(results[0].decoded_bits.count_ones(), 0);
        assert!(results[1].converged);
        assert_eq!(results[1].decoded_bits.count_ones(), 2);
        assert!(results[2].converged);
        assert_eq!(results[2].decoded_bits.count_ones(), 0);
    }

    #[test]
    fn test_batch_processing_empty_input() {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);
        let encoder = LdpcEncoder::new(code.clone()).unwrap();

        let empty_messages: Vec<BitVec> = vec![];
        let codewords = encoder.encode_batch(&empty_messages).unwrap();
        assert_eq!(codewords.len(), 0);

        let empty_llrs: Vec<Vec<Llr>> = vec![];
        let results = pooled_decode(&code, &empty_llrs, 10);
        assert_eq!(results.len(), 0);
    }

    #[test]
    fn test_cached_neighbors_correctness() {
        let code = LdpcCode::dvb_t2_normal(crate::CodeRate::Rate3_5);
        let mut expected = vec![Vec::new(); code.m()];
        for var in 0..code.n() {
            for check in code.tanner_matrix().col_iter(var) {
                expected[check].push(var as u32);
            }
        }

        let decoder = LdpcDecoder::new(code);
        let layout = decoder.edge_layout();
        for (check, neighbors) in expected.iter().enumerate() {
            let cached = &layout.check_edge_var()[layout.check_range(check)];
            assert_eq!(cached, neighbors, "check {check}");
        }
    }

    #[test]
    fn test_decoder_equivalence_with_caching() {
        let code = LdpcCode::dvb_t2_normal(crate::CodeRate::Rate3_5);

        let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(10.0)).collect();

        let mut decoder1 = LdpcDecoder::new(code.clone());
        let result1 = decoder1.decode_iterative(&llrs, 50);

        let mut decoder2 = LdpcDecoder::new(code.clone());
        let result2 = decoder2.decode_iterative(&llrs, 50);

        assert_eq!(result1.converged, result2.converged);
        assert_eq!(result1.iterations, result2.iterations);
        assert_eq!(result1.decoded_bits, result2.decoded_bits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::block::GeneratorMatrixAccess;

    #[test]
    #[should_panic(expected = "row index 2 out of bounds")]
    fn an_edge_past_the_last_check_panics() {
        LdpcCode::from_edges(2, 4, &[(2, 0)]);
    }

    #[test]
    #[should_panic(expected = "col index 4 out of bounds")]
    fn an_edge_past_the_last_variable_panics() {
        LdpcCode::from_edges(2, 4, &[(0, 4)]);
    }

    #[test]
    fn projected_checks_keep_original_pivots_and_ira_order() {
        for code in [
            LdpcCode::from_edges(2, 4, &[(0, 0), (0, 2), (1, 0), (1, 1), (1, 3)]),
            LdpcCode::from_edges(2, 4, &[(0, 1), (0, 2), (1, 0), (1, 2), (1, 3)]),
            LdpcCode::from_edges(3, 2, &[(0, 1), (1, 0), (2, 1)]),
        ] {
            let full = code.parity_check_matrix().unwrap();
            let kept = [code.n() - 1, code.n() - 2];
            let map = CoordinateMap::from_permutation(code.n(), kept).unwrap();
            let mut out = BitMatrix::identity(2);
            code.parity_check_columns_into(&map, &mut out).unwrap();
            for row in 0..2 {
                for (col, &source) in kept.iter().enumerate() {
                    assert_eq!(out.get(row, col), full.get(row, source));
                }
            }
        }
        let deficient = LdpcCode::from_edges(2, 4, &[(0, 1), (1, 1)]);
        assert_eq!(
            deficient.parity_check_columns_into(
                &CoordinateMap::identity(4),
                &mut BitMatrix::zeros(2, 4)
            ),
            deficient.parity_check_matrix().map(|_| ())
        );
    }

    #[test]
    fn discarded_pivots_cross_packed_word_boundaries() {
        for rows in [0, 1, 63, 64, 65] {
            let mut edges = Vec::new();
            for row in 0..rows {
                edges.push((row, rows - 1 - row));
                edges.push((row, rows + row));
                if row > 0 {
                    edges.push((row, rows - row));
                }
            }
            let code = LdpcCode::from_edges(rows, 2 * rows + 1, &edges);
            let columns = CoordinateMap::range(code.n(), rows, rows + 1).unwrap();
            let full = code.parity_check_matrix().unwrap();
            let mut out = BitMatrix::zeros(rows, rows + 1);
            code.parity_check_columns_into(&columns, &mut out).unwrap();
            for row in 0..rows {
                for col in 0..=rows {
                    assert_eq!(out.get(row, col), full.get(row, rows + col));
                }
            }
        }
    }

    fn first_k_columns_are_identity(code: &LdpcCode) -> bool {
        let g = GeneratorMatrixAccess::generator_matrix(code).unwrap();
        (0..code.k()).all(|i| (0..code.k()).all(|j| g.get(i, j) == (i == j)))
    }

    #[test]
    fn base_matrix_is_none_when_a_shift_exceeds_i32() {
        let limit = i32::MAX as usize;
        let at_limit =
            QuasiCyclicLdpc::from_circulants(1, 1, limit + 2, vec![QcCirculant::new(0, 0, limit)]);
        assert_eq!(at_limit.base_matrix(), Some(vec![vec![i32::MAX]]));
        let above = QuasiCyclicLdpc::from_circulants(
            1,
            1,
            limit + 2,
            vec![QcCirculant::new(0, 0, limit + 1)],
        );
        assert_eq!(above.base_matrix(), None);
    }

    #[test]
    fn test_is_systematic_message_bits_at_leading_positions() {
        // H = [1 1 1]: right-to-left pivoting gives column 2 the parity.
        let code = LdpcCode::from_edges(1, 3, &[(0, 0), (0, 1), (0, 2)]);
        assert!(code.is_systematic().unwrap());
        assert!(code.has_canonical_message_order().unwrap());
        assert!(first_k_columns_are_identity(&code));
    }

    #[test]
    fn test_message_order_is_noncanonical_when_bits_are_displaced() {
        // Column 3 of H carries no parity, so message bit 1 sits at position 3.
        let code = LdpcCode::from_edges(2, 4, &[(0, 0), (0, 1), (1, 1), (1, 2)]);
        assert_eq!(code.systematic_positions(), &[0, 3]);
        assert!(code.is_systematic().unwrap());
        assert!(!code.has_canonical_message_order().unwrap());
        assert!(!first_k_columns_are_identity(&code));
    }

    #[test]
    fn test_is_systematic_true_for_dual_diagonal_parity() {
        let edges = [(0, 0), (0, 2), (1, 1), (1, 2), (1, 3)];
        let code = LdpcCode::from_edges(2, 4, &edges);
        assert!(code.is_systematic().unwrap());
        assert!(code.has_canonical_message_order().unwrap());
        assert!(first_k_columns_are_identity(&code));
    }

    #[test]
    fn test_ldpc_code_creation() {
        let edges = vec![(0, 0), (0, 1), (1, 1), (1, 2), (2, 0), (2, 2)];
        let code = LdpcCode::from_edges(3, 4, &edges);

        assert_eq!(code.n(), 4);
        assert_eq!(code.m(), 3);
        assert_eq!(code.k(), 1);
        assert!((code.rate() - 0.25).abs() < 1e-6);
    }

    #[test]
    fn test_syndrome_computation() {
        // Single parity check code: H = [1 1 1]
        // Valid codewords have even parity
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        let code = LdpcCode::from_edges(1, 3, &edges);

        let mut valid = BitVec::new();
        for _ in 0..3 {
            valid.push_bit(false);
        }
        assert!(code.is_valid_codeword(&valid));

        let mut valid2 = BitVec::new();
        valid2.push_bit(true);
        valid2.push_bit(true);
        valid2.push_bit(false);
        assert!(code.is_valid_codeword(&valid2));

        let mut invalid = BitVec::new();
        invalid.push_bit(true);
        invalid.push_bit(false);
        invalid.push_bit(false);
        assert!(!code.is_valid_codeword(&invalid));
    }

    #[test]
    fn test_regular_ldpc_structure() {
        // Create a regular (2,4) code: 2 ones per column, 4 ones per row
        // 4 checks × 8 variables
        let mut edges = Vec::new();
        for col in 0..8 {
            let check1 = (col * 2) % 4;
            let check2 = (col * 2 + 1) % 4;
            edges.push((check1, col));
            edges.push((check2, col));
        }

        let code = LdpcCode::from_edges(4, 8, &edges);
        let h = code.tanner_matrix();

        for col in 0..8 {
            let weight = h.col_iter(col).count();
            assert_eq!(weight, 2, "Column {} should have weight 2", col);
        }

        for row in 0..4 {
            let weight = h.row_iter(row).count();
            assert_eq!(weight, 4, "Row {} should have weight 4", row);
        }
    }
}

#[cfg(test)]
mod generator_matrix_access_tests {
    use super::*;
    use crate::traits::block::GeneratorMatrixAccess;

    #[test]
    fn test_ldpc_generator_matrix_dimensions() {
        let edges = vec![
            (0, 0),
            (0, 1),
            (0, 3),
            (1, 0),
            (1, 2),
            (1, 4),
            (2, 1),
            (2, 2),
            (2, 5),
        ];
        let code = LdpcCode::from_edges(3, 7, &edges);
        let g = code.generator_matrix().unwrap();
        assert_eq!(g.rows(), 4); // k = n - m = 7 - 3
        assert_eq!(g.cols(), 7);
    }

    #[test]
    fn test_ldpc_generator_parity_orthogonality() {
        let edges = vec![(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (1, 3)];
        let code = LdpcCode::from_edges(2, 4, &edges);
        let g = code.generator_matrix().unwrap();
        let h = code.tanner_matrix().to_dense();

        let h_t = h.transpose();
        let product = &g * &h_t;

        for i in 0..product.rows() {
            for j in 0..product.cols() {
                assert!(!product.get(i, j), "G·H^T must be zero at ({}, {})", i, j);
            }
        }
    }

    #[test]
    fn test_ldpc_encoding_via_generator_produces_valid_codewords() {
        let edges = vec![
            (0, 0),
            (0, 1),
            (0, 3),
            (1, 0),
            (1, 2),
            (1, 4),
            (2, 1),
            (2, 2),
            (2, 5),
        ];
        let code = LdpcCode::from_edges(3, 7, &edges);
        let g = code.generator_matrix().unwrap();

        for i in 0..code.k() {
            let row = g.row_as_bitvec(i);
            assert!(
                code.is_valid_codeword(&row),
                "Row {} of G must be a valid codeword",
                i
            );
        }
    }

    #[test]
    fn test_ldpc_generator_cached() {
        let edges = vec![
            (0, 0),
            (0, 1),
            (0, 3),
            (1, 0),
            (1, 2),
            (1, 4),
            (2, 1),
            (2, 2),
            (2, 5),
        ];
        let code = LdpcCode::from_edges(3, 7, &edges);
        let g1 = code.generator_matrix().unwrap();
        let g2 = code.generator_matrix().unwrap();
        assert_eq!(g1, g2);
    }

    #[test]
    fn test_ldpc_small_identity_h() {
        // Simple test with H = [I_2 | P]
        // H = [1 0 | 1 1]
        //     [0 1 | 1 0]
        // Then G = [1 1 | 1 0]
        //          [1 0 | 0 1]
        let edges = vec![
            (0, 0),
            (0, 2),
            (0, 3), // First check
            (1, 1),
            (1, 2), // Second check
        ];
        let code = LdpcCode::from_edges(2, 4, &edges);
        let g = code.generator_matrix().unwrap();

        assert_eq!(g.rows(), 2); // k = 4 - 2 = 2
        assert_eq!(g.cols(), 4);

        for i in 0..code.k() {
            let row = g.row_as_bitvec(i);
            assert!(code.is_valid_codeword(&row));
        }
    }

    #[test]
    fn test_ldpc_regular_3_6() {
        let edges = vec![
            // Each variable node connects to 3 checks
            (0, 0),
            (1, 0),
            (2, 0),
            (0, 1),
            (1, 1),
            (3, 1),
            (0, 2),
            (2, 2),
            (3, 2),
            (1, 3),
            (2, 3),
            (3, 3),
            (0, 4),
            (2, 4),
            (3, 4),
            (1, 5),
            (2, 5),
            (3, 5),
        ];
        let code = LdpcCode::from_edges(4, 6, &edges);
        let g = code.generator_matrix().unwrap();

        assert_eq!(g.rows(), 2); // k = 6 - 4 = 2
        assert_eq!(g.cols(), 6);

        let h = code.tanner_matrix().to_dense();
        let h_t = h.transpose();
        let product = &g * &h_t;

        for i in 0..product.rows() {
            for j in 0..product.cols() {
                assert!(!product.get(i, j), "G·H^T must be zero");
            }
        }
    }
}

#[cfg(test)]
mod algorithm_tests {
    use super::*;
    use crate::traits::IterativeSoftDecoder;

    /// A [3,2] single parity check code.
    fn simple_parity_code() -> LdpcCode {
        let edges = vec![(0, 0), (0, 1), (0, 2)];
        LdpcCode::from_edges(1, 3, &edges)
    }

    #[test]
    fn test_decoder_config_default() {
        let config = DecoderConfig::default();
        assert_eq!(config.algorithm(), DecoderAlgorithm::MinSum);
        assert!(config.early_termination());
    }

    #[test]
    fn test_decoder_config_new_valid_normalized() {
        let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.875), true);
        assert_eq!(
            config.algorithm(),
            DecoderAlgorithm::NormalizedMinSum(0.875)
        );
    }

    #[test]
    fn test_decoder_config_new_valid_offset() {
        let config = DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(0.5), false);
        assert_eq!(config.algorithm(), DecoderAlgorithm::OffsetMinSum(0.5));
        assert!(!config.early_termination());
    }

    #[test]
    fn test_decoder_config_new_normalized_alpha_one() {
        // alpha = 1.0 is valid (upper bound inclusive)
        let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(1.0), true);
        assert_eq!(config.algorithm(), DecoderAlgorithm::NormalizedMinSum(1.0));
    }

    #[test]
    fn test_decoder_config_new_offset_beta_zero() {
        // beta = 0.0 is valid (lower bound inclusive)
        let config = DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(0.0), true);
        assert_eq!(config.algorithm(), DecoderAlgorithm::OffsetMinSum(0.0));
    }

    #[test]
    #[should_panic(expected = "NormalizedMinSum alpha must be finite and in (0.0, 1.0]")]
    fn test_decoder_config_rejects_alpha_zero() {
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.0), true);
    }

    #[test]
    #[should_panic(expected = "NormalizedMinSum alpha must be finite and in (0.0, 1.0]")]
    fn test_decoder_config_rejects_alpha_negative() {
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(-0.5), true);
    }

    #[test]
    #[should_panic(expected = "NormalizedMinSum alpha must be finite and in (0.0, 1.0]")]
    fn test_decoder_config_rejects_alpha_greater_than_one() {
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(1.1), true);
    }

    #[test]
    #[should_panic(expected = "NormalizedMinSum alpha must be finite and in (0.0, 1.0]")]
    fn test_decoder_config_rejects_alpha_nan() {
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(f32::NAN), true);
    }

    #[test]
    #[should_panic(expected = "NormalizedMinSum alpha must be finite and in (0.0, 1.0]")]
    fn test_decoder_config_rejects_alpha_inf() {
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(f32::INFINITY), true);
    }

    #[test]
    #[should_panic(expected = "OffsetMinSum beta must be finite and >= 0.0")]
    fn test_decoder_config_rejects_beta_negative() {
        DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(-0.1), true);
    }

    #[test]
    #[should_panic(expected = "OffsetMinSum beta must be finite and >= 0.0")]
    fn test_decoder_config_rejects_beta_nan() {
        DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(f32::NAN), true);
    }

    #[test]
    #[should_panic(expected = "OffsetMinSum beta must be finite and >= 0.0")]
    fn test_decoder_config_rejects_beta_inf() {
        DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(f32::INFINITY), true);
    }

    #[test]
    fn test_normalized_minsum_single_error_correction() {
        let code = simple_parity_code();
        let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.875), true);
        let mut decoder = LdpcDecoder::with_config(code, config);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result = decoder.decode_iterative(&llrs, 10);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
        assert_eq!(result.decoded_bits.count_ones(), 0);
    }

    #[test]
    fn test_offset_minsum_single_error_correction() {
        let code = simple_parity_code();
        let config = DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(0.5), true);
        let mut decoder = LdpcDecoder::with_config(code, config);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result = decoder.decode_iterative(&llrs, 10);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
        assert_eq!(result.decoded_bits.count_ones(), 0);
    }

    #[test]
    fn sum_product_reads_each_input_at_most_once() {
        for degree in [0, 1, 2, 3, 19, 256] {
            let mut reads = vec![0; degree];
            let mut outputs = vec![Llr::new(f32::NAN); degree];
            sum_product_check_row(
                |edge| {
                    reads[edge] += 1;
                    Llr::new(1.0)
                },
                &mut outputs,
                &mut vec![(0.0, 0.0); degree],
            );
            assert!(outputs.iter().all(|message| message.is_finite()));
            assert_eq!(
                reads,
                vec![usize::from(degree > 1); degree],
                "degree {degree}"
            );
        }
    }

    #[test]
    fn sum_product_excludes_zero_and_saturated_factors() {
        for values in [
            &[f32::MAX][..],
            &[f32::MIN, f32::MAX],
            &[0.0, f32::MAX, f32::MIN],
            &[f32::MAX, -0.0, f32::MIN, 1.0],
            &[f32::MIN, -0.0, f32::MAX, 0.0],
            &[f32::MIN_POSITIVE, f32::from_bits(1), -0.1],
            &[f32::MIN_POSITIVE, f32::MIN_POSITIVE, 0.25],
        ] {
            let inputs: Vec<_> = values.iter().copied().map(Llr::new).collect();
            let mut outputs = vec![Llr::new(f32::NAN); inputs.len()];
            sum_product_check_row(
                |edge| inputs[edge],
                &mut outputs,
                &mut vec![(0.0, 0.0); inputs.len()],
            );
            for (edge, output) in outputs.iter().enumerate() {
                let mut others = inputs.clone();
                others.remove(edge);
                let expected = if others.is_empty() {
                    Llr::zero()
                } else {
                    Llr::boxplus_n(&others)
                };
                assert!(output.is_finite());
                assert_eq!(
                    output.value().to_bits(),
                    expected.value().to_bits(),
                    "edge {edge} of {values:?}"
                );
            }
        }
    }

    #[test]
    fn test_sum_product_single_error_correction() {
        let code = simple_parity_code();
        let config = DecoderConfig::new(DecoderAlgorithm::SumProduct, true);
        let mut decoder = LdpcDecoder::with_config(code, config);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result = decoder.decode_iterative(&llrs, 10);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
        assert_eq!(result.decoded_bits.count_ones(), 0);
    }

    #[test]
    fn test_early_termination_reduces_iterations() {
        let code = simple_parity_code();

        let config_early = DecoderConfig::new(DecoderAlgorithm::MinSum, true);
        let mut decoder_early = LdpcDecoder::with_config(code.clone(), config_early);

        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let result_early = decoder_early.decode_iterative(&llrs, 50);
        assert!(result_early.converged);
        assert!(
            result_early.iterations < 50,
            "Should converge before max iterations"
        );

        let config_no_early = DecoderConfig::new(DecoderAlgorithm::MinSum, false);
        let mut decoder_no_early = LdpcDecoder::with_config(code, config_no_early);
        let result_no_early = decoder_no_early.decode_iterative(&llrs, 50);

        // Without early termination, always runs all max_iterations
        assert_eq!(result_no_early.iterations, 50);
        assert!(result_no_early.syndrome_check_passed);
        assert!(result_no_early.converged); // converged is set based on final syndrome when early_termination=false
    }

    #[test]
    fn test_all_algorithms_agree_on_high_snr() {
        let code = simple_parity_code();
        let llrs = vec![Llr::new(10.0), Llr::new(10.0), Llr::new(10.0)];
        let max_iter = 20;

        let algorithms = [
            DecoderAlgorithm::MinSum,
            DecoderAlgorithm::NormalizedMinSum(0.875),
            DecoderAlgorithm::OffsetMinSum(0.5),
            DecoderAlgorithm::SumProduct,
        ];

        for &algo in &algorithms {
            let config = DecoderConfig::new(algo, true);
            let mut decoder = LdpcDecoder::with_config(code.clone(), config);
            let result = decoder.decode_iterative(&llrs, max_iter);

            assert!(
                result.converged,
                "Algorithm {:?} should converge at high SNR",
                algo
            );
            assert!(
                result.syndrome_check_passed,
                "Algorithm {:?} should pass syndrome check",
                algo
            );
            assert_eq!(
                result.decoded_bits.count_ones(),
                0,
                "Algorithm {:?} should decode all-zero codeword",
                algo
            );
        }
    }

    #[test]
    fn test_sum_product_nr5g_256_121_noiseless() {
        use crate::ldpc::nr_5g::Nr5gRateMatchedDecoder;
        use crate::ldpc::QuasiCyclicLdpc;
        use crate::traits::block::BlockEncoder;
        use crate::traits::IterativeSoftDecoder;

        let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
        let target_k = rm_code.params().target_k;
        let target_n = rm_code.params().target_n;

        let message = BitVec::zeros(target_k);
        let codeword = rm_code.encode(&message).unwrap();
        assert_eq!(codeword.len(), target_n);

        let channel_llrs: Vec<Llr> = (0..target_n)
            .map(|i| {
                if codeword.get(i) {
                    Llr::new(-10.0)
                } else {
                    Llr::new(10.0)
                }
            })
            .collect();

        let mut nms_decoder = Nr5gRateMatchedDecoder::new(rm_code.clone());
        let nms_result = nms_decoder.decode_iterative(&channel_llrs, 50);
        assert!(
            nms_result.converged,
            "NMS should converge on noiseless input"
        );
        assert!(
            nms_result.syndrome_check_passed,
            "NMS should pass syndrome check"
        );
        let nms_errors = (0..target_k)
            .filter(|&i| nms_result.decoded_bits.get(i) != message.get(i))
            .count();
        assert_eq!(nms_errors, 0, "NMS should have zero bit errors");

        let mut sp_decoder = Nr5gRateMatchedDecoder::with_config(
            rm_code.clone(),
            DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
        );
        let sp_result = sp_decoder.decode_iterative(&channel_llrs, 50);

        let sp_errors = (0..target_k)
            .filter(|&i| sp_result.decoded_bits.get(i) != message.get(i))
            .count();

        assert!(
            sp_result.converged,
            "SP should converge on noiseless input (converged={}, syndrome={}, iters={}, errors={})",
            sp_result.converged,
            sp_result.syndrome_check_passed,
            sp_result.iterations,
            sp_errors
        );
        assert!(
            sp_result.syndrome_check_passed,
            "SP should pass syndrome check"
        );
        assert_eq!(sp_errors, 0, "SP should have zero bit errors");
    }

    /// `boxplus_n` stays finite for extreme LLR values, where tanh(x/2)
    /// saturates to exactly 1.0 in f32 and atanh(1.0) = Inf.
    #[test]
    fn test_boxplus_n_numerical_stability() {
        let large_msgs: Vec<Llr> = vec![
            Llr::new(15.0),
            Llr::new(12.0),
            Llr::new(10.0),
            Llr::new(8.0),
            Llr::new(15.0),
        ];
        let result = Llr::boxplus_n(&large_msgs);
        assert!(
            result.is_finite(),
            "boxplus_n should not produce Inf for large positive LLRs, got {}",
            result.value()
        );

        // Mix of large positive and zero (punctured positions)
        let mixed_msgs: Vec<Llr> = vec![
            Llr::new(15.0),
            Llr::new(0.0),
            Llr::new(10.0),
            Llr::new(15.0),
        ];
        let result = Llr::boxplus_n(&mixed_msgs);
        assert!(
            result.is_finite(),
            "boxplus_n with a zero input should be finite, got {}",
            result.value()
        );
        // tanh(0/2) = 0, so product = 0, atanh(0) = 0
        assert_eq!(
            result.value(),
            0.0,
            "boxplus_n with a zero input should return 0"
        );

        let huge_msgs: Vec<Llr> = vec![Llr::new(50.0), Llr::new(30.0), Llr::new(40.0)];
        let result = Llr::boxplus_n(&huge_msgs);
        assert!(
            result.is_finite(),
            "boxplus_n should not produce Inf for very large LLRs, got {}",
            result.value()
        );

        assert!(
            Llr::boxplus_n(&large_msgs).value().abs() < 20.0,
            "boxplus_n of moderate LLRs should produce a bounded result"
        );
    }

    #[test]
    fn test_all_algorithms_converge_on_11_codeword() {
        let code = simple_parity_code();
        // [1,1,0] is a valid codeword (even parity)
        let llrs = vec![Llr::new(-10.0), Llr::new(-10.0), Llr::new(10.0)];
        let max_iter = 20;

        let algorithms = [
            DecoderAlgorithm::MinSum,
            DecoderAlgorithm::NormalizedMinSum(0.875),
            DecoderAlgorithm::OffsetMinSum(0.5),
            DecoderAlgorithm::SumProduct,
        ];

        for &algo in &algorithms {
            let config = DecoderConfig::new(algo, true);
            let mut decoder = LdpcDecoder::with_config(code.clone(), config);
            let result = decoder.decode_iterative(&llrs, max_iter);

            assert!(
                result.converged,
                "Algorithm {:?} should converge for [1,1,0]",
                algo
            );
            assert_eq!(
                result.decoded_bits.count_ones(),
                2,
                "Algorithm {:?} should decode to [1,1,0]",
                algo
            );
        }
    }
}

#[cfg(test)]
mod decoder_proptests {
    use super::*;
    use crate::traits::IterativeSoftDecoder;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn sum_product_matches_independent_excluded_products(
            inputs in prop::collection::vec(-20.0f32..=20.0, 2..=64),
        ) {
            let mut outputs = vec![Llr::new(f32::NAN); inputs.len()];
            sum_product_check_row(
                |edge| Llr::new(inputs[edge]),
                &mut outputs,
                &mut vec![(0.0, 0.0); inputs.len()],
            );
            let factor = |&x: &f32| (x / 2.0).tanh();
            for (edge, output) in outputs.iter().enumerate() {
                let before: f32 = inputs[..edge].iter().map(factor).product();
                let after: f32 = inputs[edge + 1..].iter().rev().map(factor).product();
                let expected = Llr::from_tanh_product(before * after);
                prop_assert!(output.is_finite());
                prop_assert_eq!(output.value().to_bits(), expected.value().to_bits());
            }
        }

        #[test]
        fn test_algorithm_variants_agree_at_high_snr(
            alpha in 0.5f32..=1.0f32,
            beta in 0.0f32..=1.0f32,
            snr_mag in 5.0f32..20.0f32,
        ) {
            // Single parity check code [3,2]
            let edges = vec![(0, 0), (0, 1), (0, 2)];
            let code = LdpcCode::from_edges(1, 3, &edges);

            let llrs = vec![Llr::new(snr_mag), Llr::new(snr_mag), Llr::new(snr_mag)];

            let config_ms = DecoderConfig::new(DecoderAlgorithm::MinSum, true);
            let mut decoder_ms = LdpcDecoder::with_config(code.clone(), config_ms);
            let result_ms = decoder_ms.decode_iterative(&llrs, 20);

            let config_nms = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(alpha), true);
            let mut decoder_nms = LdpcDecoder::with_config(code.clone(), config_nms);
            let result_nms = decoder_nms.decode_iterative(&llrs, 20);

            let config_oms = DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(beta), true);
            let mut decoder_oms = LdpcDecoder::with_config(code, config_oms);
            let result_oms = decoder_oms.decode_iterative(&llrs, 20);

            prop_assert!(result_ms.converged, "MinSum should converge");
            prop_assert!(result_nms.converged, "NormalizedMinSum should converge");
            prop_assert!(result_oms.converged, "OffsetMinSum should converge");

            prop_assert_eq!(result_ms.decoded_bits.count_ones(), 0);
            prop_assert_eq!(result_nms.decoded_bits.count_ones(), 0);
            prop_assert_eq!(result_oms.decoded_bits.count_ones(), 0);
        }
    }
}

#[cfg(test)]
mod encoder_preparation_tests {
    use super::*;

    fn ira_code() -> LdpcCode {
        let k = 4;
        let mut edges = vec![
            (0, 0),
            (0, 1),
            (1, 1),
            (1, 2),
            (2, 2),
            (2, 3),
            (3, 0),
            (3, 3),
        ];
        edges.extend([
            (0, k),
            (1, k),
            (1, k + 1),
            (2, k + 1),
            (2, k + 2),
            (3, k + 2),
            (3, k + 3),
        ]);
        LdpcCode::from_edges(4, 8, &edges)
    }

    fn rref_code() -> LdpcCode {
        LdpcCode::from_edges(2, 4, &[(0, 0), (0, 1), (1, 1), (1, 2)])
    }

    #[test]
    fn ldpc_workspaces_carry_the_parity_check_fingerprint() {
        let different = LdpcCode::from_edges(2, 4, &[(0, 0), (0, 2), (1, 1), (1, 2)]);
        crate::fingerprint::assert_fingerprint_contract(rref_code, different, |code| {
            let workspace = code.encode_workspace().unwrap();
            assert_eq!(code.fingerprint, workspace.fingerprint);
            workspace.fingerprint
        });
    }

    /// The address of the preparation a workspace or encoder holds.
    fn kind_address(kind: &EncoderKind) -> *const () {
        match kind {
            EncoderKind::Ira(encoder) => Arc::as_ptr(encoder).cast(),
            EncoderKind::Ru(matrices) => Arc::as_ptr(matrices).cast(),
        }
    }

    fn scratch_address(workspace: &LdpcEncodeWorkspace) -> *const () {
        match &workspace.scratch {
            LdpcScratch::Ira { encoder, .. } => Arc::as_ptr(encoder).cast(),
            LdpcScratch::Ru { matrices, .. } => Arc::as_ptr(matrices).cast(),
        }
    }

    #[test]
    fn one_preparation_serves_clones_encoders_and_workers() {
        for code in [ira_code(), rref_code()] {
            let clone = code.clone();
            let workers = clone
                .encode_workspaces(NonZeroUsize::new(3).unwrap())
                .unwrap();
            let encoder = LdpcEncoder::new(code.clone()).unwrap();
            let more = encoder
                .encode_workspaces(NonZeroUsize::new(2).unwrap())
                .unwrap();
            let single = code.encode_workspace().unwrap();
            assert!(Arc::ptr_eq(&code.prepared_encoder, &clone.prepared_encoder));
            let reference = scratch_address(&single);
            assert_eq!(kind_address(&encoder.impl_.kind), reference);
            for workspace in workers.iter().chain(&more) {
                assert_eq!(scratch_address(workspace), reference);
            }
        }
    }

    #[test]
    fn an_encoder_seeds_its_code_preparation() {
        let code = rref_code();
        assert!(code.prepared_encoder.get().is_none());
        let encoder = LdpcEncoder::new(code.clone()).unwrap();
        let seeded = code.prepared_encoder.get().unwrap().as_ref().unwrap();
        assert_eq!(
            kind_address(&seeded.kind),
            kind_address(&encoder.impl_.kind)
        );

        let again = LdpcEncoder::new(code).unwrap();
        assert_eq!(
            kind_address(&again.impl_.kind),
            kind_address(&encoder.impl_.kind)
        );
    }
}

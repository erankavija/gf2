//! Generalized LDPC (GLDPC) codes with quasi-cyclic structure, after
//! `@/citation/Lentmaier2010a`: check nodes use component codes in place of
//! single-parity-check constraints, and circulant permutation matrices build
//! the adjacency matrix.

use crate::grand::{OrbGrand, OrbGrandConfig, SoGrand};
use crate::llr::Llr;
use crate::traits::block::{
    copy_binary_matrix, validate_length, validate_matrix_shape, BlockCode as CanonicalBlockCode,
    BlockEncoder, GeneratorMatrixAccess, ParityCheckMatrixAccess,
};
use crate::traits::{DecoderResult, IterativeSoftDecoder, SoftDecoder};
use crate::transform::CoordinateMap;
use crate::CodeError;
use gf2_core::gfp::Fp;
use gf2_core::{BitMatrix, BitVec};

/// An `(n_c, k_c)` BCH component code used at GLDPC check nodes.
#[derive(Clone)]
pub struct BchComponentCode {
    n_c: usize,
    k_c: usize,
    t: usize,
    /// Parity-check matrix H of the component code (r x n_c where r = n_c - k_c):
    /// the column indices of the ones in each row.
    h_rows: Vec<Vec<usize>>,
    /// Number of parity checks (n_c - k_c).
    num_checks: usize,
}

impl std::fmt::Debug for BchComponentCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BchComponentCode")
            .field("n_c", &self.n_c)
            .field("k_c", &self.k_c)
            .field("t", &self.t)
            .field("num_checks", &self.num_checks)
            .finish()
    }
}

impl BchComponentCode {
    /// Creates a BCH component code with parameters `(n, k, t)`: the
    /// narrow-sense primitive BCH code of designed distance `2t + 1`.
    ///
    /// # Panics
    ///
    /// Panics unless `n = 2^m - 1 > k`, `t > 0`, and that code has dimension
    /// `k`.
    pub fn new(n: usize, k: usize, t: usize) -> Self {
        use crate::bch::spec::{BinaryBchCode, DesignedDistance};
        use crate::traits::block::{
            BlockCode as CanonicalBlockCode,
            GeneratorMatrixAccess as CanonicalGeneratorMatrixAccess,
        };

        assert!(n > k, "Codeword length must exceed message length");
        assert!(t > 0, "Error correction capability must be positive");

        let m = (2usize..)
            .find(|&m| (1usize << m) > n)
            .expect("Could not find suitable extension field degree");
        assert_eq!(
            n,
            (1usize << m) - 1,
            "BCH component length must be the primitive length 2^m - 1"
        );

        // The narrow-sense primitive BCH code over the auto-selected GF(2^m)
        // uses the standard primitive polynomial, and its designed distance
        // 2t + 1 gives the consecutive-root generator (LCM of the minimal
        // polynomials of alpha^1..alpha^(2t)).
        let designed_distance =
            DesignedDistance::try_from(2 * t as u64 + 1).expect("a positive BCH designed distance");
        let bch = BinaryBchCode::<u64>::primitive_narrow_sense_auto(m, designed_distance)
            .expect("a valid binary BCH construction");
        assert_eq!(
            CanonicalBlockCode::k(&bch),
            k,
            "BCH component dimension must match the requested k"
        );

        // Compute generator matrix G (k x n); canonical BCH uses the
        // systematic user layout G = [I_k | P], so H = [P^T | I_r] over GF(2).
        let g =
            CanonicalGeneratorMatrixAccess::generator_matrix(&bch).expect("BCH generator matrix");
        let r = n - k;

        // H row i has 1s at the columns j with G[j][k+i] = 1, plus column k+i.
        let mut h_rows = Vec::with_capacity(r);
        for i in 0..r {
            let mut row_ones = Vec::new();
            for j in 0..k {
                if g.get(j, k + i) {
                    row_ones.push(j);
                }
            }
            row_ones.push(k + i);
            h_rows.push(row_ones);
        }

        Self {
            n_c: n,
            k_c: k,
            t,
            h_rows,
            num_checks: r,
        }
    }

    /// Returns the component codeword length.
    pub fn n(&self) -> usize {
        self.n_c
    }

    /// Returns the component message dimension.
    pub fn k(&self) -> usize {
        self.k_c
    }

    /// Returns the error correction capability.
    pub fn t(&self) -> usize {
        self.t
    }

    /// Returns the number of parity checks (n - k) in the component code.
    pub fn num_checks(&self) -> usize {
        self.num_checks
    }

    /// Checks whether a word satisfies all parity checks of the component code.
    ///
    /// # Panics
    ///
    /// Panics if `word.len() != n_c`.
    pub fn is_valid_codeword(&self, word: &BitVec) -> bool {
        assert_eq!(
            word.len(),
            self.n_c,
            "Word length must equal n_c = {}",
            self.n_c
        );
        for row in &self.h_rows {
            let parity: usize = row.iter().filter(|&&col| word.get(col)).count();
            if !parity.is_multiple_of(2) {
                return false;
            }
        }
        true
    }

    /// Returns the parity-check matrix of the component code as a dense
    /// `num_checks` x `n_c` `BitMatrix`.
    pub fn h_matrix(&self) -> BitMatrix {
        let mut h = BitMatrix::zeros(self.num_checks, self.n_c);
        for (row_idx, row_ones) in self.h_rows.iter().enumerate() {
            for &col in row_ones {
                h.set(row_idx, col, true);
            }
        }
        h
    }
}

/// Creates an extended BCH component code with parameters
/// (n_bch + 1, k_bch, t_bch) by appending an overall parity-check bit to a
/// BCH(n_bch, k_bch, t_bch) code.
///
/// The extension adds one row to H: the all-ones row (overall even parity).
///
/// # Panics
///
/// Panics under the conditions of [`BchComponentCode::new`].
pub fn extended_bch_component(n_bch: usize, k_bch: usize, t_bch: usize) -> BchComponentCode {
    use crate::bch::spec::{BinaryBchCode, DesignedDistance};
    use crate::traits::block::{
        BlockCode as CanonicalBlockCode, GeneratorMatrixAccess as CanonicalGeneratorMatrixAccess,
    };

    let n_ext = n_bch + 1;
    let r_ext = n_ext - k_bch;

    assert!(n_bch > k_bch, "Codeword length must exceed message length");
    assert!(t_bch > 0, "Error correction capability must be positive");

    let m = (2usize..)
        .find(|&m| (1usize << m) > n_bch)
        .expect("Could not find suitable extension field degree");
    assert_eq!(
        n_bch,
        (1usize << m) - 1,
        "BCH component length must be the primitive length 2^m - 1"
    );

    let designed_distance =
        DesignedDistance::try_from(2 * t_bch as u64 + 1).expect("a positive BCH designed distance");
    let bch = BinaryBchCode::<u64>::primitive_narrow_sense_auto(m, designed_distance)
        .expect("a valid binary BCH construction");
    assert_eq!(
        CanonicalBlockCode::k(&bch),
        k_bch,
        "BCH component dimension must match the requested k"
    );

    // Canonical BCH uses the systematic user layout G = [I_k | P].
    let g = CanonicalGeneratorMatrixAccess::generator_matrix(&bch).expect("BCH generator matrix");

    let r_bch = n_bch - k_bch;

    // Build H rows from BCH parity-check matrix: H_bch = [P^T | I_r]
    let mut h_rows = Vec::with_capacity(r_ext);

    for i in 0..r_bch {
        let mut row_ones = Vec::new();
        for j in 0..k_bch {
            if g.get(j, k_bch + i) {
                row_ones.push(j);
            }
        }
        row_ones.push(k_bch + i);
        h_rows.push(row_ones);
    }

    let parity_row: Vec<usize> = (0..n_ext).collect();
    h_rows.push(parity_row);

    BchComponentCode {
        n_c: n_ext,
        k_c: k_bch,
        t: t_bch,
        h_rows,
        num_checks: r_ext,
    }
}

/// A quasi-cyclic Generalized LDPC code.
///
/// Constructed using circulant permutation matrices following the `@/citation/Lentmaier2010a`
/// construction. Each check node corresponds to a component code rather than a
/// single parity check.
///
/// # Code Parameters
///
/// For component code `(n_c, k_c)`:
/// - Code length: `n_c^2`
/// - Dimension: `n_c^2 - rank(H)` (computed from the expanded parity-check matrix)
/// - Number of check nodes: `2 * n_c` (each of degree `n_c`)
///
/// # Structure
///
/// The adjacency matrix `Gamma` is a `2 x n_c` block matrix of `n_c x n_c`
/// circulant permutation matrices:
///
/// ```text
/// Row 0: [I^0, I^0, ..., I^0]        (n_c identity blocks)
/// Row 1: [I^0, I^1, ..., I^(n_c-1)]  (n_c circulant blocks with shifts 0..n_c-1)
/// ```
///
/// where `I^i` is the `n_c x n_c` identity matrix right-rotated by `i` positions.
#[derive(Clone)]
pub struct QcGldpcCode {
    component: BchComponentCode,
    n: usize,
    k: usize,
    num_check_nodes: usize,
    /// For each check node, the indices of its n_c connected variable nodes.
    /// check_node_vars[i] has length n_c, listing global variable indices.
    check_node_vars: Vec<Vec<usize>>,
    /// For each variable node, the list of (check_node_idx, position_within_check)
    /// pairs indicating which check nodes it belongs to and at what position.
    var_check_map: Vec<Vec<(usize, usize)>>,
    /// Non-pivot column indices from RREF, used as systematic (information) positions.
    systematic_positions: Vec<usize>,
    cached_generator: std::sync::Arc<std::sync::OnceLock<BitMatrix>>,
}

impl std::fmt::Debug for QcGldpcCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QcGldpcCode")
            .field("component", &self.component)
            .field("n", &self.n)
            .field("k", &self.k)
            .field("num_check_nodes", &self.num_check_nodes)
            .finish()
    }
}

impl QcGldpcCode {
    /// Creates a QC-GLDPC code using the `@/citation/Lentmaier2010a` construction.
    ///
    /// Builds a GLDPC code with length `n_c^2` from a BCH
    /// component code with parameters `(n_c, k_c, t)`.
    ///
    /// # Panics
    ///
    /// Panics under the conditions of [`BchComponentCode::new`].
    pub fn lentmaier(n_c: usize, k_c: usize, t: usize) -> Self {
        let component = BchComponentCode::new(n_c, k_c, t);
        Self::from_component(component)
    }

    /// Creates a (1024, 646) QC-GLDPC code using eBCH(32, 26) as the component code.
    ///
    /// This is the target construction from `@/citation/Lentmaier2010a` for comparison
    /// with 5G NR LDPC codes in `@/citation/Yuan2025` (Fig. 7).
    ///
    /// The component is the extended BCH(32, 26) derived from BCH(31, 26, 1).
    /// The full-rank formula k = n² − 2n(n−k) gives 1024 − 384 = 640; the QC
    /// circulant adjacency structure leaves 6 linearly dependent rows in H,
    /// so rank(H) = 378 and k = 1024 − 378 = 646.
    pub fn lentmaier_1024() -> Self {
        let component = extended_bch_component(31, 26, 1);
        Self::from_component(component)
    }

    /// Creates a QC-GLDPC code from an existing component code.
    ///
    /// # Complexity
    ///
    /// One RREF of the dense `2 * n_c * (n_c - k_c)` x `n_c^2` parity-check
    /// matrix.
    pub fn from_component(component: BchComponentCode) -> Self {
        let n_c = component.n();
        let num_check_nodes = 2 * n_c;
        let n = n_c * n_c;

        // Variables are indexed 0..n_c^2, laid out as n_c blocks of n_c.
        // Variable (block_col * n_c + offset) for block_col in 0..n_c, offset in 0..n_c.
        //
        // Check node (row_block * n_c + row_offset):
        //   row_block = 0: Gamma[0][j] = I_n^0 for all j
        //     -> check (0 * n_c + row_offset) connects to variable (j * n_c + row_offset)
        //        for each block column j, at position j within the check node.
        //   row_block = 1: Gamma[1][j] = I_n^j
        //     -> check (1 * n_c + row_offset) connects to
        //        variable (j * n_c + (row_offset + j) mod n_c)
        //        for each block column j, at position j within the check node.
        let mut check_node_vars = Vec::with_capacity(num_check_nodes);

        for row_offset in 0..n_c {
            let mut vars = Vec::with_capacity(n_c);
            for block_col in 0..n_c {
                vars.push(block_col * n_c + row_offset);
            }
            check_node_vars.push(vars);
        }

        for row_offset in 0..n_c {
            let mut vars = Vec::with_capacity(n_c);
            for block_col in 0..n_c {
                let col_offset = (row_offset + block_col) % n_c;
                vars.push(block_col * n_c + col_offset);
            }
            check_node_vars.push(vars);
        }

        let mut var_check_map: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
        for (check_idx, vars) in check_node_vars.iter().enumerate() {
            for (pos, &var_idx) in vars.iter().enumerate() {
                var_check_map[var_idx].push((check_idx, pos));
            }
        }

        // The formula k = n - 2*n_c*(n_c - k_c) assumes full rank, but the QC
        // structure introduces linear dependencies among check rows, so the
        // rank comes from RREF.
        let reduced = Self::reduce_parity_checks(&component, n, &check_node_vars);
        let k = n - reduced.rank;
        let systematic_positions = (0..n)
            .filter(|col| !reduced.pivot_cols.contains(col))
            .collect();

        Self {
            component,
            n,
            k,
            num_check_nodes,
            check_node_vars,
            var_check_map,
            systematic_positions,
            cached_generator: std::sync::Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Returns the total code length (n_c^2).
    pub fn code_n(&self) -> usize {
        self.n
    }

    /// Returns the code dimension.
    pub fn code_k(&self) -> usize {
        self.k
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        CanonicalBlockCode::k(self) as f64 / CanonicalBlockCode::n(self) as f64
    }

    /// Returns the number of check nodes (2 * n_c).
    pub fn num_check_nodes(&self) -> usize {
        self.num_check_nodes
    }

    /// Returns a reference to the component code.
    pub fn component(&self) -> &BchComponentCode {
        &self.component
    }

    /// Returns the systematic (information) positions in the codeword.
    ///
    /// These are the non-pivot columns from RREF of H. Message bit `i` sits at
    /// codeword position `systematic_positions()[i]`.
    pub fn systematic_positions(&self) -> &[usize] {
        &self.systematic_positions
    }

    /// Returns the variable indices connected to a given check node.
    ///
    /// # Panics
    ///
    /// Panics if `check >= num_check_nodes`.
    pub fn check_variables(&self, check: usize) -> &[usize] {
        assert!(
            check < self.num_check_nodes,
            "Check node index {} out of range (num_check_nodes = {})",
            check,
            self.num_check_nodes
        );
        &self.check_node_vars[check]
    }

    /// Checks if a codeword satisfies all GLDPC check node constraints.
    ///
    /// # Panics
    ///
    /// Panics if `codeword.len() != code_n()`.
    pub fn is_valid_codeword(&self, codeword: &BitVec) -> bool {
        assert_eq!(codeword.len(), self.n, "Codeword length must be {}", self.n);

        for check_vars in &self.check_node_vars {
            let mut local = BitVec::with_capacity(self.component.n());
            for &var_idx in check_vars {
                local.push_bit(codeword.get(var_idx));
            }
            if !self.component.is_valid_codeword(&local) {
                return false;
            }
        }
        true
    }

    fn reduce_parity_checks(
        component: &BchComponentCode,
        n: usize,
        check_node_vars: &[Vec<usize>],
    ) -> gf2_core::Rref<BitMatrix> {
        let checks_per_node = component.num_checks();
        let mut h = BitMatrix::zeros(check_node_vars.len() * checks_per_node, n);
        for (node, variables) in check_node_vars.iter().enumerate() {
            for (check, columns) in component.h_rows.iter().enumerate() {
                let row = node * checks_per_node + check;
                for &col in columns {
                    h.set(row, variables[col], true);
                }
            }
        }
        h.rref_with_metadata()
    }

    /// Computes the generator matrix using RREF on the parity-check matrix.
    ///
    /// Uses the stored `systematic_positions` (non-pivot columns from RREF)
    /// to ensure encoding and decoding use exactly the same information positions.
    ///
    /// # Complexity
    ///
    /// O(m^2 * n) for RREF where m = number of parity checks, n = code length.
    fn compute_generator_matrix(&self) -> BitMatrix {
        let reduced = Self::reduce_parity_checks(&self.component, self.n, &self.check_node_vars);
        let rank = reduced.rank;
        let h_rref = reduced.matrix;
        let pivot_cols = reduced.pivot_cols;
        let n = self.n;

        let k = n - rank;
        assert_eq!(
            k, self.k,
            "Computed dimension {} does not match expected {}",
            k, self.k
        );

        let systematic_positions = &self.systematic_positions;
        assert_eq!(systematic_positions.len(), k);

        // Build G (k x n): G = [I_k columns at systematic_positions, parity elsewhere]
        let mut g = BitMatrix::zeros(k, n);

        for (i, &sys_col) in systematic_positions.iter().enumerate() {
            g.set(i, sys_col, true);
        }

        for (msg_idx, &sys_col) in systematic_positions.iter().enumerate() {
            for (check_idx, &parity_col) in pivot_cols.iter().enumerate() {
                if h_rref.get(check_idx, sys_col) {
                    g.set(msg_idx, parity_col, true);
                }
            }
        }

        g
    }

    fn cached_generator(&self) -> &BitMatrix {
        self.cached_generator
            .get_or_init(|| self.compute_generator_matrix())
    }
}

impl BlockEncoder for QcGldpcCode {
    fn encode_into(&self, message: &BitVec, codeword: &mut BitVec) -> Result<(), CodeError> {
        validate_length(self.k, message.len())?;
        validate_length(self.n, codeword.len())?;
        self.cached_generator()
            .matvec_transpose_into(message, codeword);
        Ok(())
    }
}

impl CanonicalBlockCode for QcGldpcCode {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Self::Symbol {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        self.code_k()
    }

    fn n(&self) -> usize {
        self.code_n()
    }
}

impl GeneratorMatrixAccess for QcGldpcCode {
    type GeneratorMatrix = BitMatrix;

    fn generator_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        validate_matrix_shape(out, self.k, self.n)?;
        copy_binary_matrix(self.cached_generator(), out)
    }

    fn generator_matrix(&self) -> Result<BitMatrix, CodeError> {
        Ok(self.cached_generator().clone())
    }

    fn is_systematic(&self) -> Result<bool, CodeError> {
        Ok(true)
    }

    fn has_canonical_message_order(&self) -> Result<bool, CodeError> {
        Ok(self.systematic_positions.iter().copied().eq(0..self.k))
    }
}

impl ParityCheckMatrixAccess for QcGldpcCode {
    type ParityCheckMatrix = BitMatrix;

    /// Each half contains disjoint full-rank component checks, so the
    /// expanded check count is at most twice the rank. Only pivot columns
    /// and the requested output columns need expansion.
    fn parity_check_columns_into(
        &self,
        columns: &CoordinateMap,
        out: &mut BitMatrix,
    ) -> Result<(), CodeError> {
        crate::traits::block::validate_check_columns(self, columns, out)?;
        let checks = self.component.num_checks();
        let ones = |col: usize| {
            self.var_check_map[col].iter().flat_map(|&(node, pos)| {
                self.component
                    .h_rows
                    .iter()
                    .enumerate()
                    .filter_map(move |(row, support)| {
                        support.contains(&pos).then_some(node * checks + row)
                    })
            })
        };
        let mut basis = crate::ldpc::CheckBasis::new(self.num_check_nodes * checks);
        let mut info = self.systematic_positions.iter().copied().peekable();
        for col in 0..self.n {
            if info.next_if_eq(&col).is_none() {
                basis.insert(ones(col));
            }
        }
        for col in 0..out.cols() {
            basis.write_column(ones(columns.mother_position(col)?), out, col);
        }
        Ok(())
    }

    /// Writes the independent rows of the reduced component constraints.
    /// Elimination costs O(m² · n) bit operations for m expanded checks.
    fn parity_check_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        validate_matrix_shape(out, self.redundancy(), self.n)?;
        let reduced = Self::reduce_parity_checks(&self.component, self.n, &self.check_node_vars);
        debug_assert_eq!(reduced.rank, out.rows());
        for row in 0..out.rows() {
            out.row_words_mut(row)
                .copy_from_slice(reduced.matrix.row_words(row));
        }
        Ok(())
    }
}

/// Configuration for the GLDPC BP decoder.
#[derive(Debug, Clone)]
pub struct GldpcDecoderConfig {
    /// Extrinsic information scaling factor (damping).
    /// Applied to check-to-variable messages: `ext *= alpha`.
    pub alpha: f32,
    /// Maximum absolute LLR value for variable-node beliefs and
    /// variable-to-check messages.
    pub llr_saturation: f32,
}

impl Default for GldpcDecoderConfig {
    fn default() -> Self {
        Self {
            alpha: 0.7,
            llr_saturation: 25.0,
        }
    }
}

/// Iteration cap of `decode_soft` and `decode_soft_with_result` on
/// [`GldpcDecoder`].
pub const SOFT_DECODE_MAX_ITERATIONS: usize = 50;

/// Belief-propagation decoder for QC-GLDPC codes with component SISO check nodes.
///
/// Unlike standard LDPC BP decoding (where check nodes compute box-plus), GLDPC
/// check nodes run a full SISO decoder on the component code. Variable node
/// updates remain standard BP: posterior = channel LLR + sum of incoming
/// check-to-variable messages, outgoing = posterior - incoming from that check.
pub struct GldpcDecoder {
    code: QcGldpcCode,
    config: GldpcDecoderConfig,
    /// Configuration of `component_sogrand`, from which `decode_soft` builds
    /// its own decoder.
    orbgrand_config: OrbGrandConfig,
    /// Current posterior beliefs for each variable node.
    beliefs: Vec<Llr>,
    /// Check-to-variable messages: check_to_var[check][position] -> Llr.
    check_to_var: Vec<Vec<Llr>>,
    /// Variable-to-check messages: var_to_check[var][idx_in_var_check_map] -> Llr.
    var_to_check: Vec<Vec<Llr>>,
    /// SOGRAND decoder for the component code, shared by all check nodes.
    component_sogrand: SoGrand,
    /// Lookup table: var_check_idx[var][check_idx] -> index in var_check_map[var].
    var_check_idx: Vec<std::collections::HashMap<usize, usize>>,
    last_iterations: usize,
}

impl std::fmt::Debug for GldpcDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GldpcDecoder")
            .field("code", &self.code)
            .field("config", &self.config)
            .field("beliefs_len", &self.beliefs.len())
            .field("last_iterations", &self.last_iterations)
            .finish_non_exhaustive()
    }
}

impl GldpcDecoder {
    /// Creates a GLDPC decoder for the given code, with SOGRAND check nodes
    /// and the default [`GldpcDecoderConfig`].
    pub fn new(code: QcGldpcCode) -> Self {
        // An all-ones parity-check row makes the component an even code.
        let n_c = code.component().n();
        let is_even = code
            .component()
            .h_rows
            .iter()
            .any(|row| row.len() == n_c && (0..n_c).all(|i| row.contains(&i)));

        let orbgrand_config = OrbGrandConfig {
            list_size: 4,
            even_code: is_even,
            max_queries: 100_000,
            ..OrbGrandConfig::default()
        };
        Self::with_config(code, orbgrand_config, GldpcDecoderConfig::default())
    }

    /// Creates a GLDPC decoder with a custom ORBGRAND configuration for the
    /// component SOGRAND check node decoder and the default
    /// [`GldpcDecoderConfig`].
    pub fn with_sogrand_config(code: QcGldpcCode, orbgrand_config: OrbGrandConfig) -> Self {
        Self::with_config(code, orbgrand_config, GldpcDecoderConfig::default())
    }

    /// Creates a GLDPC decoder with custom ORBGRAND and decoder configurations.
    ///
    /// # Panics
    ///
    /// Panics if `orbgrand_config.list_size` is zero.
    pub fn with_config(
        code: QcGldpcCode,
        orbgrand_config: OrbGrandConfig,
        decoder_config: GldpcDecoderConfig,
    ) -> Self {
        let n = code.code_n();

        let h_matrix = code.component().h_matrix();
        let orbgrand = OrbGrand::new(h_matrix, orbgrand_config.clone());
        let component_sogrand = SoGrand::new(orbgrand);

        let check_to_var: Vec<Vec<Llr>> = code
            .check_node_vars
            .iter()
            .map(|vars| vec![Llr::zero(); vars.len()])
            .collect();

        let var_to_check: Vec<Vec<Llr>> = code
            .var_check_map
            .iter()
            .map(|checks| vec![Llr::zero(); checks.len()])
            .collect();

        let var_check_idx: Vec<std::collections::HashMap<usize, usize>> = code
            .var_check_map
            .iter()
            .map(|var_checks| {
                var_checks
                    .iter()
                    .enumerate()
                    .map(|(vc_idx, &(ci, _))| (ci, vc_idx))
                    .collect()
            })
            .collect();

        Self {
            code,
            config: decoder_config,
            orbgrand_config,
            beliefs: vec![Llr::zero(); n],
            check_to_var,
            var_to_check,
            component_sogrand,
            var_check_idx,
            last_iterations: 0,
        }
    }

    /// Performs check node update using full SISO-SOGRAND component decoding.
    ///
    /// For each check node, collects variable-to-check messages, runs
    /// SOGRAND to obtain extrinsic LLRs, and stores them as
    /// check-to-variable messages.
    fn check_node_update(&mut self) {
        let n_c = self.code.component().n();

        for (check_idx, check_vars) in self.code.check_node_vars.iter().enumerate() {
            let mut input_llrs = Vec::with_capacity(n_c);
            for &var_idx in check_vars.iter() {
                let vc_idx = self.var_check_idx[var_idx][&check_idx];
                input_llrs.push(self.var_to_check[var_idx][vc_idx]);
            }

            let siso_result = self.component_sogrand.decode_siso(&input_llrs);

            let alpha = self.config.alpha;
            for (pos, ext) in siso_result.extrinsic_llrs.into_iter().enumerate() {
                self.check_to_var[check_idx][pos] = Llr::new(alpha * ext.value());
            }
        }
    }

    /// Performs standard BP variable node update.
    ///
    /// For each variable: posterior = channel_llr + sum(incoming check-to-var).
    /// Outgoing variable-to-check = posterior - incoming from that check.
    fn variable_node_update(&mut self, channel_llrs: &[Llr]) {
        let sat = self.config.llr_saturation;
        for (var, checks) in self.code.var_check_map.iter().enumerate() {
            let mut total = channel_llrs[var].value();
            for &(check_idx, pos) in checks {
                total += self.check_to_var[check_idx][pos].value();
            }
            self.beliefs[var] = Llr::new(total.clamp(-sat, sat));

            for (idx, &(check_idx, pos)) in checks.iter().enumerate() {
                let incoming = self.check_to_var[check_idx][pos].value();
                self.var_to_check[var][idx] = Llr::new((total - incoming).clamp(-sat, sat));
            }
        }
    }

    /// Makes hard decisions based on current beliefs.
    fn hard_decode(&self) -> BitVec {
        let mut decoded = BitVec::with_capacity(self.code.code_n());
        for &belief in &self.beliefs {
            decoded.push_bit(belief.hard_decision());
        }
        decoded
    }
}

impl SoftDecoder for GldpcDecoder {
    fn k(&self) -> usize {
        self.code.k
    }

    fn n(&self) -> usize {
        self.code.n
    }

    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode_soft_with_result(llrs).decoded_bits
    }

    /// Reports the [`Self::decode_iterative`] result at
    /// [`SOFT_DECODE_MAX_ITERATIONS`] of an equally configured decoder built
    /// for the call.
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode_iterative`] does.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        Self::with_config(
            self.code.clone(),
            self.orbgrand_config.clone(),
            self.config.clone(),
        )
        .decode_iterative(llrs, SOFT_DECODE_MAX_ITERATIONS)
    }
}

impl IterativeSoftDecoder for GldpcDecoder {
    /// Decodes using iterative BP with SISO component check nodes and returns
    /// the bits at the systematic positions with convergence metadata.
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len() != n`.
    /// Panics if any LLR has a NaN magnitude and at least one iteration runs.
    fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
        assert_eq!(
            llrs.len(),
            self.n(),
            "LLR length must equal n = {}",
            self.n()
        );

        for check_msgs in &mut self.check_to_var {
            for msg in check_msgs.iter_mut() {
                *msg = Llr::zero();
            }
        }

        for (var, checks) in self.code.var_check_map.iter().enumerate() {
            self.var_to_check[var][..checks.len()].fill(llrs[var]);
        }

        for (var, &llr) in llrs.iter().enumerate() {
            self.beliefs[var] = llr;
        }

        let mut iterations = 0;
        let mut converged = false;

        for iter in 0..max_iterations {
            iterations = iter + 1;

            self.check_node_update();

            self.variable_node_update(llrs);

            let decoded = self.hard_decode();
            if self.code.is_valid_codeword(&decoded) {
                converged = true;
                break;
            }
        }

        self.last_iterations = iterations;
        let decoded_codeword = self.hard_decode();
        let syndrome_passed = self.code.is_valid_codeword(&decoded_codeword);

        let k = self.code.code_k();
        let mut message = BitVec::with_capacity(k);
        for &sys_col in self.code.systematic_positions() {
            message.push_bit(decoded_codeword.get(sys_col));
        }

        DecoderResult::new(message, iterations, converged, syndrome_passed)
    }

    fn last_iteration_count(&self) -> usize {
        self.last_iterations
    }

    fn reset(&mut self) {
        for check_msgs in &mut self.check_to_var {
            for msg in check_msgs.iter_mut() {
                *msg = Llr::zero();
            }
        }
        for var_msgs in &mut self.var_to_check {
            for msg in var_msgs.iter_mut() {
                *msg = Llr::zero();
            }
        }
        for belief in &mut self.beliefs {
            *belief = Llr::zero();
        }
        self.last_iterations = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projected_component_checks_preserve_the_reduced_basis() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let full = code.parity_check_matrix().unwrap();
        let kept = [48, 2, 15, 0];
        let map = CoordinateMap::from_permutation(49, &kept).unwrap();
        let mut out = BitMatrix::zeros(full.rows(), kept.len());
        code.parity_check_columns_into(&map, &mut out).unwrap();
        for row in 0..full.rows() {
            for (col, &source) in kept.iter().enumerate() {
                assert_eq!(out.get(row, col), full.get(row, source));
            }
        }
    }

    #[test]
    fn test_component_code_parameters() {
        let comp = BchComponentCode::new(7, 4, 1);
        assert_eq!(comp.n(), 7);
        assert_eq!(comp.k(), 4);
        assert_eq!(comp.t(), 1);
        assert_eq!(comp.num_checks(), 3);
    }

    #[test]
    fn test_component_code_zero_is_codeword() {
        let comp = BchComponentCode::new(7, 4, 1);
        let zero = BitVec::zeros(7);
        assert!(comp.is_valid_codeword(&zero));
    }

    #[test]
    fn test_component_code_validates_bch_codewords() {
        use crate::bch::spec::{BinaryBchCode, DesignedDistance};
        use crate::traits::block::BlockEncoder as CanonicalBlockEncoder;

        let bch = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            3,
            DesignedDistance::try_from(3).expect("a positive BCH designed distance"),
        )
        .expect("a valid binary BCH construction");

        let comp = BchComponentCode::new(7, 4, 1);

        for pattern in 0u8..16 {
            let mut msg = BitVec::with_capacity(4);
            for bit in 0..4 {
                msg.push_bit((pattern >> bit) & 1 == 1);
            }
            let cw = CanonicalBlockEncoder::encode(&bch, &msg).expect("valid BCH encode");
            assert!(
                comp.is_valid_codeword(&cw),
                "BCH codeword for pattern {} should be valid",
                pattern
            );
        }
    }

    #[test]
    fn test_component_code_rejects_errors() {
        use crate::bch::spec::{BinaryBchCode, DesignedDistance};
        use crate::traits::block::BlockEncoder as CanonicalBlockEncoder;

        let bch = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            3,
            DesignedDistance::try_from(3).expect("a positive BCH designed distance"),
        )
        .expect("a valid binary BCH construction");
        let comp = BchComponentCode::new(7, 4, 1);

        let msg = BitVec::ones(4);
        let cw = CanonicalBlockEncoder::encode(&bch, &msg).expect("valid BCH encode");
        assert!(comp.is_valid_codeword(&cw));

        let mut corrupted = cw.clone();
        corrupted.set(0, !corrupted.get(0));
        assert!(!comp.is_valid_codeword(&corrupted));
    }

    #[test]
    fn test_component_h_matrix_dimensions() {
        let comp = BchComponentCode::new(7, 4, 1);
        let h = comp.h_matrix();
        assert_eq!(h.rows(), 3); // num_checks = 7 - 4 = 3
        assert_eq!(h.cols(), 7);
    }

    #[test]
    fn test_sogrand_siso_extrinsic_for_valid_codeword() {
        let comp = BchComponentCode::new(7, 4, 1);
        let h = comp.h_matrix();
        let orbgrand = OrbGrand::new(h, OrbGrandConfig::default());
        let sogrand = SoGrand::new(orbgrand);

        let llrs: Vec<Llr> = vec![Llr::new(5.0); 7];
        let result = sogrand.decode_siso(&llrs);

        for ext in &result.extrinsic_llrs {
            assert!(
                ext.value() >= -0.01,
                "Extrinsic {} should be non-negative for valid all-zeros",
                ext.value()
            );
        }
    }

    #[test]
    fn test_lentmaier_7_4_1_parameters() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        assert_eq!(code.code_n(), 49);
        assert!(code.code_k() > 0);
        assert!(code.code_k() < code.code_n());
        assert_eq!(code.num_check_nodes(), 14);
    }

    #[test]
    fn test_encode_matches_bit_serial_generator_product() {
        let code = QcGldpcCode::lentmaier_1024();
        let k = code.code_k();
        let g = code.cached_generator();
        let mut messages = vec![BitVec::zeros(k), BitVec::ones(k)];
        for bit in [0, 1, 63, 64, 65, k - 1] {
            let mut message = BitVec::zeros(k);
            message.set(bit, true);
            messages.push(message);
        }
        let mut alternating = BitVec::zeros(k);
        (0..k).step_by(2).for_each(|i| alternating.set(i, true));
        messages.push(alternating);
        messages.push(BitVec::random_seeded(k, 0x44a5_591b));

        for message in &messages {
            let mut expected = BitVec::zeros(code.code_n());
            for j in 0..code.code_n() {
                expected.set(
                    j,
                    (0..k).fold(false, |acc, i| acc ^ (message.get(i) & g.get(i, j))),
                );
            }
            let codeword = BlockEncoder::encode(&code, message).unwrap();
            assert_eq!(codeword.words(), expected.words());
            assert!(code.is_valid_codeword(&codeword));
        }
    }

    /// Per-column bit-serial reference encoder, the test oracle.
    fn bit_serial_encode(code: &QcGldpcCode, message: &BitVec) -> BitVec {
        let g = code.cached_generator();
        let mut codeword = BitVec::zeros(code.n);
        for i in 0..code.k {
            if message.get(i) {
                for j in 0..code.n {
                    if g.get(i, j) {
                        codeword.set(j, !codeword.get(j));
                    }
                }
            }
        }
        codeword
    }

    #[test]
    fn test_encode_matches_bit_serial_oracle_on_every_row() {
        // n = 49, n = 64 (one full word) and n = 1024 with k = 646, whose
        // message crosses bits 63/64/65 and ends mid-word.
        let codes = [
            QcGldpcCode::lentmaier(7, 4, 1),
            QcGldpcCode::from_component(extended_bch_component(7, 4, 1)),
            QcGldpcCode::lentmaier_1024(),
        ];
        for code in &codes {
            let (n, k) = (code.code_n(), code.code_k());
            let mut messages: Vec<BitVec> = (0..k)
                .map(|bit| {
                    let mut message = BitVec::zeros(k);
                    message.set(bit, true);
                    message
                })
                .collect();
            messages.extend((0..8).map(|seed| BitVec::random_seeded(k, 0x44a5_591b ^ seed)));
            for message in &messages {
                let codeword = BlockEncoder::encode(code, message).unwrap();
                assert_eq!(codeword.len(), n);
                assert_eq!(
                    codeword.words(),
                    bit_serial_encode(code, message).words(),
                    "n={n} k={k}"
                );
            }
        }
    }

    #[test]
    fn test_check_node_degree() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        for check in 0..code.num_check_nodes() {
            assert_eq!(
                code.check_variables(check).len(),
                7,
                "Check {} should have degree 7",
                check
            );
        }
    }

    #[test]
    fn test_variable_node_degree() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        for (var, checks) in code.var_check_map[..code.code_n()].iter().enumerate() {
            assert_eq!(
                checks.len(),
                2,
                "Variable {} should participate in 2 checks",
                var
            );
        }
    }

    #[test]
    fn test_check_node_vars_distinct() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        for check in 0..code.num_check_nodes() {
            let vars = code.check_variables(check);
            let mut sorted = vars.to_vec();
            sorted.sort();
            sorted.dedup();
            assert_eq!(
                sorted.len(),
                vars.len(),
                "Check {} should have distinct variable connections",
                check
            );
        }
    }

    #[test]
    fn test_all_variables_covered() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut covered = vec![false; code.code_n()];
        for check in 0..code.num_check_nodes() {
            for &var in code.check_variables(check) {
                covered[var] = true;
            }
        }
        assert!(
            covered.iter().all(|&c| c),
            "All variables should be covered"
        );
    }

    #[test]
    fn test_encode_zero_message() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let msg = BitVec::zeros(code.code_k());
        let cw = code.encode(&msg).unwrap();
        assert_eq!(cw.len(), code.code_n());
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_encode_produces_valid_codeword() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);

        let num_patterns = 1u32 << code.code_k().min(7);
        for pattern in 0u32..num_patterns {
            let mut msg = BitVec::with_capacity(code.code_k());
            for bit in 0..code.code_k() {
                msg.push_bit(if bit < 32 {
                    (pattern >> bit) & 1 == 1
                } else {
                    false
                });
            }
            let cw = code.encode(&msg).unwrap();
            assert!(
                code.is_valid_codeword(&cw),
                "Codeword for pattern {} should be valid",
                pattern
            );
        }
    }

    #[test]
    fn test_encode_all_codewords_valid() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let k = code.code_k();
        let num_patterns: u32 = if k <= 16 { 1u32 << k } else { 1024 };
        for pattern in 0u32..num_patterns {
            let mut msg = BitVec::with_capacity(k);
            for bit in 0..k {
                msg.push_bit(if bit < 32 {
                    (pattern >> bit) & 1 == 1
                } else {
                    false
                });
            }
            let cw = code.encode(&msg).unwrap();
            assert!(
                code.is_valid_codeword(&cw),
                "Codeword for pattern {} should be valid",
                pattern
            );
        }
    }

    #[test]
    fn test_encode_distinct_codewords() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let k = code.code_k();
        let num_patterns: u32 = if k <= 16 { 1u32 << k } else { 1024 };
        let mut codewords = std::collections::HashSet::new();

        for pattern in 0u32..num_patterns {
            let mut msg = BitVec::with_capacity(k);
            for bit in 0..k {
                msg.push_bit(if bit < 32 {
                    (pattern >> bit) & 1 == 1
                } else {
                    false
                });
            }
            let cw = code.encode(&msg).unwrap();
            let key: Vec<bool> = (0..code.code_n()).map(|i| cw.get(i)).collect();
            codewords.insert(key);
        }

        assert_eq!(
            codewords.len(),
            num_patterns as usize,
            "All tested codewords should be distinct"
        );
    }

    #[test]
    fn test_encode_wrong_length() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let msg = BitVec::zeros(3);
        assert!(code.encode(&msg).is_err());
    }

    #[test]
    fn test_generator_matrix_dimensions() {
        use crate::traits::block::GeneratorMatrixAccess;
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let g = code.generator_matrix().unwrap();
        assert_eq!(g.rows(), code.code_k());
        assert_eq!(g.cols(), code.code_n());
    }

    #[test]
    fn test_decoder_creation() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let decoder = GldpcDecoder::new(code.clone());
        assert_eq!(decoder.k(), code.code_k());
        assert_eq!(decoder.n(), code.code_n());
    }

    #[test]
    fn test_decode_all_zeros() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());

        let llrs: Vec<Llr> = vec![Llr::new(10.0); code.code_n()];
        let result = decoder.decode_iterative(&llrs, 20);

        assert!(result.converged, "Should converge for clean all-zeros");
        assert!(result.syndrome_check_passed);
        assert_eq!(result.decoded_bits.len(), code.code_k());
        for i in 0..code.code_k() {
            assert!(!result.decoded_bits.get(i), "Bit {} should be 0", i);
        }
    }

    #[test]
    fn test_decode_encoded_message() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());

        let mut msg = BitVec::with_capacity(code.code_k());
        for i in 0..code.code_k() {
            msg.push_bit(i % 2 == 0);
        }
        let cw = code.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..code.code_n())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-10.0)
                } else {
                    Llr::new(10.0)
                }
            })
            .collect();

        let result = decoder.decode_iterative(&llrs, 20);
        assert!(result.converged, "Should converge with clean LLRs");
        assert!(result.syndrome_check_passed);
    }

    #[test]
    fn test_decode_with_noise() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());

        let msg = BitVec::zeros(code.code_k());
        let cw = code.encode(&msg).unwrap();

        let mut llrs: Vec<Llr> = (0..code.code_n())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-3.0)
                } else {
                    Llr::new(3.0)
                }
            })
            .collect();

        llrs[0] = Llr::new(0.5);

        let result = decoder.decode_iterative(&llrs, 30);
        assert!(
            result.converged,
            "Should converge with moderate noise (iterations: {})",
            result.iterations
        );
    }

    #[test]
    fn test_decoder_reset() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());

        let llrs: Vec<Llr> = vec![Llr::new(10.0); code.code_n()];
        decoder.decode_iterative(&llrs, 5);

        assert!(decoder.last_iteration_count() > 0);

        decoder.reset();
        assert_eq!(decoder.last_iteration_count(), 0);
    }

    #[test]
    fn test_decoder_max_iterations_respected() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());

        let llrs: Vec<Llr> = vec![Llr::new(0.01); code.code_n()];
        let result = decoder.decode_iterative(&llrs, 3);
        assert!(result.iterations <= 3);
    }

    #[test]
    #[should_panic(expected = "LLR length must equal n")]
    fn test_decode_wrong_llr_length() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());
        let llrs: Vec<Llr> = vec![Llr::new(1.0); 10];
        decoder.decode_iterative(&llrs, 5);
    }

    #[test]
    fn test_row_block_0_is_identity() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let n_c = 7;

        for i in 0..n_c {
            let vars = code.check_variables(i);
            let expected: Vec<usize> = (0..n_c).map(|j| j * n_c + i).collect();
            assert_eq!(vars, &expected, "Row block 0, check {} mismatch", i);
        }
    }

    #[test]
    fn test_row_block_1_has_circulant_shifts() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let n_c = 7;

        for i in 0..n_c {
            let check = n_c + i; // offset by row block 0
            let vars = code.check_variables(check);
            let expected: Vec<usize> = (0..n_c).map(|j| j * n_c + (i + j) % n_c).collect();
            assert_eq!(vars, &expected, "Row block 1, check {} mismatch", i);
        }
    }

    #[test]
    fn test_block_encoder_trait() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        assert_eq!(CanonicalBlockCode::k(&code), code.code_k());
        assert_eq!(CanonicalBlockCode::n(&code), code.code_n());

        let msg = BitVec::zeros(code.code_k());
        let cw = BlockEncoder::encode(&code, &msg).unwrap();
        assert_eq!(cw.len(), code.code_n());
    }

    #[test]
    fn test_soft_decoder_trait() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let decoder = GldpcDecoder::new(code.clone());

        assert_eq!(SoftDecoder::k(&decoder), code.code_k());
        assert_eq!(SoftDecoder::n(&decoder), code.code_n());
    }

    #[test]
    fn test_extended_bch_component_parameters() {
        let comp = extended_bch_component(31, 26, 1);
        assert_eq!(comp.n(), 32);
        assert_eq!(comp.k(), 26);
        assert_eq!(comp.num_checks(), 6); // 32 - 26
    }

    #[test]
    fn test_extended_bch_zero_is_valid() {
        let comp = extended_bch_component(31, 26, 1);
        let zero = BitVec::zeros(32);
        assert!(comp.is_valid_codeword(&zero));
    }

    #[test]
    fn test_extended_bch_overall_parity() {
        let comp = extended_bch_component(31, 26, 1);
        // The last H row is all-ones (overall even parity).
        let mut odd_weight = BitVec::zeros(32);
        odd_weight.set(0, true); // weight 1 = odd
        assert!(!comp.is_valid_codeword(&odd_weight));
    }

    #[test]
    fn test_lentmaier_1024_parameters() {
        let code = QcGldpcCode::lentmaier_1024();
        assert_eq!(code.code_n(), 1024);
        // eBCH(32,26): n_c=32, k_c=26, r_c=6
        // Full-rank formula: k = 1024 - 2*32*6 = 640.
        // The 2*32*6 = 384 check rows have only 378 independent rows,
        // giving k = 1024 - 378 = 646.
        assert_eq!(
            code.code_k(),
            646,
            "Dimension must be 646 (full-rank 640 + 6 rank-deficient)"
        );
        assert_eq!(code.num_check_nodes(), 64); // 2 * 32
        assert_eq!(code.component().n(), 32);
        assert_eq!(code.component().k(), 26);
    }

    #[test]
    fn test_lentmaier_1024_encode_zero() {
        let code = QcGldpcCode::lentmaier_1024();
        let msg = BitVec::zeros(code.code_k());
        let cw = code.encode(&msg).unwrap();
        assert_eq!(cw.len(), 1024);
        assert_eq!(cw.count_ones(), 0);
        assert!(code.is_valid_codeword(&cw));
    }

    #[test]
    fn test_lentmaier_1024_encode_valid() {
        let code = QcGldpcCode::lentmaier_1024();
        let mut msg = BitVec::zeros(code.code_k());
        msg.set(0, true);
        msg.set(1, true);
        let cw = code.encode(&msg).unwrap();
        assert_eq!(cw.len(), 1024);
        assert!(code.is_valid_codeword(&cw));
    }

    #[test]
    #[ignore = "slow: GLDPC BP decode on 1024-node Lentmaier code"]
    fn test_lentmaier_1024_decode_clean() {
        let code = QcGldpcCode::lentmaier_1024();
        let mut decoder = GldpcDecoder::new(code.clone());

        let msg = BitVec::zeros(code.code_k());
        let cw = code.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..1024)
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-8.0)
                } else {
                    Llr::new(8.0)
                }
            })
            .collect();

        let result = decoder.decode_iterative(&llrs, 10);
        assert!(result.converged, "Should converge with clean LLRs");
    }

    #[test]
    fn test_roundtrip_encode_decode_small() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let mut decoder = GldpcDecoder::new(code.clone());
        let k = code.code_k();

        let num_patterns = 1u32 << k.min(7);
        for pattern in 1u32..num_patterns {
            let mut msg = BitVec::with_capacity(k);
            for bit in 0..k {
                msg.push_bit(if bit < 32 {
                    (pattern >> bit) & 1 == 1
                } else {
                    false
                });
            }

            let cw = code.encode(&msg).unwrap();

            let llrs: Vec<Llr> = (0..code.code_n())
                .map(|i| {
                    if cw.get(i) {
                        Llr::new(-10.0)
                    } else {
                        Llr::new(10.0)
                    }
                })
                .collect();

            decoder.reset();
            let result = decoder.decode_iterative(&llrs, 20);
            assert!(
                result.converged,
                "Pattern {}: should converge with noiseless LLRs",
                pattern
            );
            assert_eq!(
                result.decoded_bits, msg,
                "Pattern {}: decode(encode(msg)) must equal msg",
                pattern
            );
        }
    }

    #[test]
    fn test_roundtrip_encode_decode_1024() {
        let code = QcGldpcCode::lentmaier_1024();
        let mut decoder = GldpcDecoder::new(code.clone());
        let k = code.code_k();

        for seed in &[1u64, 42, 0xDEADBEEF, 0x12345678] {
            let mut msg = BitVec::with_capacity(k);
            let mut rng = gf2_core::rng::Lcg::new(*seed);
            for _ in 0..k {
                msg.push_bit((rng.next_u64() >> 33) & 1 == 1);
            }

            let cw = code.encode(&msg).unwrap();
            assert!(
                code.is_valid_codeword(&cw),
                "Seed {}: encoded codeword must be valid",
                seed
            );

            let llrs: Vec<Llr> = (0..code.code_n())
                .map(|i| {
                    if cw.get(i) {
                        Llr::new(-10.0)
                    } else {
                        Llr::new(10.0)
                    }
                })
                .collect();

            decoder.reset();
            let result = decoder.decode_iterative(&llrs, 20);
            assert!(
                result.converged,
                "Seed {}: should converge with noiseless LLRs",
                seed
            );
            assert_eq!(
                result.decoded_bits, msg,
                "Seed {}: decode(encode(msg)) must equal msg",
                seed
            );
        }
    }

    #[test]
    fn test_systematic_positions_used_consistently() {
        let code = QcGldpcCode::lentmaier(7, 4, 1);
        let k = code.code_k();
        let sys_pos = code.systematic_positions();
        assert_eq!(sys_pos.len(), k);

        let mut msg = BitVec::with_capacity(k);
        for i in 0..k {
            msg.push_bit(i % 3 == 0);
        }
        let cw = code.encode(&msg).unwrap();

        for (i, &col) in sys_pos.iter().enumerate() {
            assert_eq!(
                cw.get(col),
                msg.get(i),
                "Systematic position {}: cw[{}] should equal msg[{}]",
                i,
                col,
                i
            );
        }
    }

    #[test]
    #[ignore = "slow: SOGRAND diagnostic for eBCH(32,26) over multiple LLR/budget configs"]
    fn test_sogrand_ebch32_cumulative_probability_diagnostic() {
        use crate::grand::{OneLineIntercept, OrbGrand, OrbGrandConfig, SoGrand};

        let comp = extended_bch_component(31, 26, 1);
        assert_eq!(comp.n(), 32);
        assert_eq!(comp.k(), 26);
        let h = comp.h_matrix();

        for (label, llr_mag) in [
            ("strong (3dB channel)", 4.0_f32),
            ("moderate (BP early)", 1.5),
            ("weak (BP struggling)", 0.5),
        ] {
            eprintln!(
                "\n=== eBCH(32,26) SOGRAND Diagnostic: {} (|LLR|={:.1}) ===",
                label, llr_mag
            );

            let llrs: Vec<Llr> = vec![Llr::new(llr_mag); 32];

            for max_q in [1_000_usize, 65_536, 1_000_000] {
                let config = OrbGrandConfig {
                    max_queries: max_q,
                    list_size: 4,
                    even_code: true,
                    systematic: false,
                    list_bler_stop_threshold: None,
                    one_line_intercept: OneLineIntercept::Auto,
                };
                let orb = OrbGrand::new(h.clone(), config.clone());
                let sogrand = SoGrand::new(orb);
                let result = sogrand.decode_siso(&llrs);

                let orb2 = OrbGrand::new(h.clone(), config);
                let orb_result = orb2.decode(&llrs);

                let cum_prob = orb_result.cumulative_probability();
                let avg_ext = result
                    .extrinsic_llrs
                    .iter()
                    .map(|l| l.value().abs() as f64)
                    .sum::<f64>()
                    / 32.0;

                eprintln!("  max_queries={:>9}: cum_prob={:.6e}, P(C\\L)={:.6e}, avg_ext={:.4}, queries={}",
                    max_q, cum_prob, result.list_bler_prediction, avg_ext, orb_result.query_count);
            }
        }
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn test_linearity_sum_of_codewords(a_pat in 0u32..128, b_pat in 0u32..128) {
                let code = QcGldpcCode::lentmaier(7, 4, 1);
                let k = code.code_k();

                let mut msg_a = BitVec::with_capacity(k);
                let mut msg_b = BitVec::with_capacity(k);
                for bit in 0..k {
                    msg_a.push_bit((a_pat >> bit) & 1 == 1);
                    msg_b.push_bit((b_pat >> bit) & 1 == 1);
                }

                let cw_a = code.encode(&msg_a).unwrap();
                let cw_b = code.encode(&msg_b).unwrap();

                let mut cw_sum = cw_a.clone();
                cw_sum.xor_into(&cw_b);

                prop_assert!(
                    code.is_valid_codeword(&cw_sum),
                    "XOR of two codewords must be a valid codeword"
                );
            }

            #[test]
            fn test_encoding_preserves_message_bits_structure(pattern in 0u32..128) {
                let code = QcGldpcCode::lentmaier(7, 4, 1);
                let k = code.code_k();

                let mut msg = BitVec::with_capacity(k);
                for bit in 0..k {
                    msg.push_bit((pattern >> bit) & 1 == 1);
                }

                let cw = code.encode(&msg).unwrap();
                prop_assert_eq!(cw.len(), code.code_n());
                prop_assert!(code.is_valid_codeword(&cw));
                for (i, &col) in code.systematic_positions().iter().enumerate() {
                    prop_assert_eq!(cw.get(col), msg.get(i), "message bit {} at column {}", i, col);
                }
            }
        }
    }
}

#[cfg(test)]
mod simulation_integration {
    use super::*;
    use crate::simulation::{BpskAwgnChannel, SimulationConfig, SimulationRunner};

    #[test]
    fn test_gldpc_with_simulation_runner() {
        // Use the small BCH(7,4) component for speed
        let component = BchComponentCode::new(7, 4, 1);
        let code = QcGldpcCode::from_component(component.clone());
        let mut decoder = GldpcDecoder::new(code.clone());

        let channel = BpskAwgnChannel;
        let mut config = SimulationConfig::quick_test();
        config.eb_n0_points_db = vec![crate::EbN0Db(8.0)];
        config.max_frames = 5;
        config.min_errors = 1;

        let results = SimulationRunner::run_coded_iterative(&code, &mut decoder, &channel, &config);
        assert_eq!(results.points.len(), 1);
        assert!(results.points[0].num_frames > 0);
    }
}

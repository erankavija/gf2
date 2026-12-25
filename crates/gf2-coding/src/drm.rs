//! Reed-Muller subcodes used as component codes with GRAND-family decoders,
//! after the dRM ensemble of `@/citation/CoskunPfister2022`. Generators are
//! held in systematic form `G = [I_k | P]` with `H = [P^T | I_r]`, in a
//! coordinate order permuted so that the pivot columns come first.

use crate::linear::LinearBlockCode;
use crate::traits::block::BlockCode as CanonicalBlockCode;
use crate::traits::block::{BlockEncoder, GeneratorMatrixAccess, ParityCheckMatrixAccess};
use crate::CodeError;
use gf2_core::gfp::Fp;
use gf2_core::{BitMatrix, BitVec};
use std::sync::OnceLock;

static DRM_32_21_CACHE: OnceLock<LinearBlockCode> = OnceLock::new();

/// Why [`DrmCode::extended_rm`] builds no code.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExtendedRmError {
    /// The codeword length `2^m` exceeds the one word the search represents.
    TooManyVariables {
        /// Requested number of variables `m`.
        variables: usize,
        /// Largest number of variables the search supports.
        limit: usize,
    },
    /// The search found no further row at the minimum distance it keeps.
    DistanceUnreached {
        /// Requested number of rows.
        requested: usize,
        /// Number of rows found.
        found: usize,
        /// Minimum distance the search keeps.
        minimum_distance: usize,
    },
}

impl std::fmt::Display for ExtendedRmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyVariables { variables, limit } => {
                write!(f, "{variables} variables exceed the supported {limit}")
            }
            Self::DistanceUnreached {
                requested,
                found,
                minimum_distance,
            } => write!(
                f,
                "found {found} of {requested} rows with minimum distance {minimum_distance}"
            ),
        }
    }
}

impl std::error::Error for ExtendedRmError {}

/// A decreasing Reed-Muller code, held as a systematic
/// [`LinearBlockCode`].
#[derive(Debug, Clone)]
pub struct DrmCode {
    inner: LinearBlockCode,
}

impl DrmCode {
    /// Constructs the code spanned by the first `k` monomials over `m`
    /// variables, ordered by degree then lexicographically, evaluated at the
    /// 2^m points of GF(2)^m.
    ///
    /// # Panics
    ///
    /// Panics if `m` is 0, if `2^m` overflows `usize`, or if `k` exceeds 2^m.
    ///
    /// # Complexity
    ///
    /// O(k * 2^m) for monomial evaluation, plus O(k^2 * n) for Gaussian
    /// elimination to produce the systematic generator matrix.
    pub fn new(m: usize, k: usize) -> Self {
        assert!(m > 0, "m must be positive");
        let n = u32::try_from(m)
            .ok()
            .and_then(|m| 1usize.checked_shl(m))
            .expect("2^m overflows usize");
        assert!(k <= n, "k must not exceed 2^m = {}", n);

        let monomials = Self::enumerate_monomials(m, k);
        assert_eq!(monomials.len(), k);

        let mut g = BitMatrix::zeros(k, n);
        for (row, mono) in monomials.iter().enumerate() {
            for point in 0..n {
                let val = Self::evaluate_monomial(mono, point, m);
                if val {
                    g.set(row, point, true);
                }
            }
        }

        let (g_sys, h) = Self::systematic_form(g);

        let inner = LinearBlockCode::new_systematic(g_sys, Some(h));
        Self { inner }
    }

    /// Creates a (2^m, k) code by extending RM(r,m) with greedy
    /// d\_min-maximizing rows from the polar transform.
    ///
    /// The base is the largest RM(r,m) with at most `k` rows. Each extension
    /// row is a random XOR combination of polar-transform rows, drawn from an
    /// RNG seeded by `(m, k)` and accepted only if the extended code keeps
    /// the target d\_min.
    ///
    /// # Errors
    ///
    /// Returns [`ExtendedRmError::TooManyVariables`] if `m > 5` (a codeword
    /// must fit one `u32`), and [`ExtendedRmError::DistanceUnreached`] if the
    /// greedy search does not find enough extension rows with the required
    /// d\_min.
    ///
    /// # Panics
    ///
    /// Panics if `m` or `k` is 0, or if `k > 2^m` for a supported `m`.
    ///
    /// # Complexity
    ///
    /// O(2^k) per candidate extension row, for the coset weight check.
    pub fn extended_rm(m: usize, k: usize) -> Result<Self, ExtendedRmError> {
        const LIMIT: usize = u32::BITS.ilog2() as usize;
        assert!(m > 0, "m must be positive");
        assert!(k > 0, "k must be positive");
        // `2^m` need not fit a `usize` above the limit.
        if m > LIMIT {
            return Err(ExtendedRmError::TooManyVariables {
                variables: m,
                limit: LIMIT,
            });
        }
        let n = 1usize << m;
        assert!(k <= n, "k must be in 1..={n}");

        let inner = Self::build_extended_rm(m, k)?;
        Ok(Self { inner })
    }

    /// The (32, 21, 6) code of [`extended_rm(5, 21)`](Self::extended_rm),
    /// built once per process and cloned from the cache.
    ///
    /// d\_min = 6 is the maximum for a binary linear (32, 21) code by the
    /// Hamming sphere-packing bound.
    pub fn drm_32_21() -> Self {
        let inner = DRM_32_21_CACHE.get_or_init(|| {
            Self::build_extended_rm(5, 21).expect("the seeded search finds the (32, 21, 6) code")
        });
        Self {
            inner: inner.clone(),
        }
    }

    /// Alias for [`drm_32_21`](Self::drm_32_21).
    pub fn drm_32_21_dynamic() -> Self {
        Self::drm_32_21()
    }

    /// Returns the codeword length.
    pub fn n(&self) -> usize {
        self.inner.n()
    }

    /// Returns the message length.
    pub fn k(&self) -> usize {
        self.inner.k()
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }

    /// Returns whether all codewords have even Hamming weight.
    pub fn is_even(&self) -> bool {
        let g = self.inner.generator();
        for i in 0..self.inner.k() {
            let mut weight = 0;
            for j in 0..self.inner.n() {
                if g.get(i, j) {
                    weight += 1;
                }
            }
            if weight & 1 != 0 {
                return false;
            }
        }
        true
    }

    /// Returns the inner [`LinearBlockCode`].
    pub fn inner(&self) -> &LinearBlockCode {
        &self.inner
    }

    /// Rows of the polar transform G\_N, N = 2^m, as bit words: row i has
    /// bit j set iff (i AND j) == j (the Kronecker power of [[1,0],[1,1]]).
    fn polar_transform(m: usize) -> Vec<u32> {
        let n = 1usize << m;
        (0..n)
            .map(|i| {
                let mut row = 0u32;
                for j in 0..n {
                    if (i & j) == j {
                        row |= 1u32 << j;
                    }
                }
                row
            })
            .collect()
    }

    /// Selects the largest RM(r,m) with at most `k_max` rows: the polar
    /// transform rows whose index has popcount >= m-r.
    ///
    /// Returns `(base_rows, popcount_threshold, base_dmin)` with
    /// `popcount_threshold = m-r` and `base_dmin = 2^(m-r)`.
    fn select_rm_base(g_n: &[u32], m: usize, k_max: usize) -> (Vec<u32>, u32, usize) {
        let n = g_n.len();

        let mut best_threshold = m as u32; // RM(0,m): only the all-ones row
        for threshold in 0..=m as u32 {
            let count = (0..n)
                .filter(|&i| (i as u32).count_ones() >= threshold)
                .count();
            if count <= k_max {
                best_threshold = threshold;
                break;
            }
        }

        let base_rows: Vec<u32> = (0..n)
            .filter(|&i| (i as u32).count_ones() >= best_threshold)
            .map(|i| g_n[i])
            .collect();

        // d_min of RM(r,m) = 2^(m-r) where r = m - threshold
        let r = m as u32 - best_threshold;
        let base_dmin = 1usize << (m as u32 - r);

        (base_rows, best_threshold, base_dmin)
    }

    /// Construction behind [`Self::extended_rm`].
    fn build_extended_rm(m: usize, k: usize) -> Result<LinearBlockCode, ExtendedRmError> {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};

        let n = 1usize << m;
        let g_n = Self::polar_transform(m);

        let (mut rows, _threshold, base_dmin) = Self::select_rm_base(&g_n, m, k);
        let k_base = rows.len();

        if k_base >= k {
            rows.truncate(k);
            return Ok(Self::rows_to_code(&rows, n));
        }

        let target_dmin = Self::compute_target_dmin(m, k, base_dmin);

        let seed = Self::deterministic_seed(m, k);

        let k_ext = k - k_base;
        let mut rng = StdRng::seed_from_u64(seed);

        let mut codewords = Self::enumerate_codewords_internal(&rows);

        let max_candidates_per_row = 100_000;
        for _ in 0..k_ext {
            let mut found_row = false;
            for _ in 0..max_candidates_per_row {
                let mut candidate = 0u32;
                for &g_row in &g_n {
                    if rng.gen_bool(0.5) {
                        candidate ^= g_row;
                    }
                }
                if candidate == 0 || candidate.count_ones() < target_dmin as u32 {
                    continue;
                }

                // Only the new coset `candidate ^ c` can lower d_min.
                let coset_ok = codewords
                    .iter()
                    .all(|&c| (candidate ^ c).count_ones() >= target_dmin as u32);

                if coset_ok {
                    let new_codewords: Vec<u32> =
                        codewords.iter().map(|&c| candidate ^ c).collect();
                    codewords.extend_from_slice(&new_codewords);
                    rows.push(candidate);
                    found_row = true;
                    break;
                }
            }
            if !found_row {
                return Err(ExtendedRmError::DistanceUnreached {
                    requested: k,
                    found: rows.len(),
                    minimum_distance: target_dmin,
                });
            }
        }

        Ok(Self::rows_to_code(&rows, n))
    }

    /// Target d\_min for the greedy extension.
    fn compute_target_dmin(m: usize, k: usize, base_dmin: usize) -> usize {
        let n = 1usize << m;
        match (n, k) {
            (32, 21) => 6,
            (16, 11) => 4,
            _ => {
                let half = base_dmin / 2;
                if half >= 4 {
                    half
                } else {
                    4.min(base_dmin)
                }
            }
        }
    }

    /// Seed of the extension search; seed 3 yields d\_min = 6 for (32, 21).
    fn deterministic_seed(m: usize, k: usize) -> u64 {
        match (1usize << m, k) {
            (32, 21) => 3,
            _ => {
                // The multiplier is 2^64 / φ.
                (m as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (k as u64)
            }
        }
    }

    /// Converts a set of generator row words into a `LinearBlockCode`
    /// in systematic form.
    fn rows_to_code(rows: &[u32], n: usize) -> LinearBlockCode {
        let k = rows.len();
        let mut g = BitMatrix::zeros(k, n);
        for (row, &word) in rows.iter().enumerate() {
            for col in 0..n {
                if (word >> col) & 1 == 1 {
                    g.set(row, col, true);
                }
            }
        }

        let (g_sys, h) = Self::systematic_form(g);
        LinearBlockCode::new_systematic(g_sys, Some(h))
    }

    /// All 2^k codewords spanned by `rows`, in Gray-code order of the message.
    fn enumerate_codewords_internal(rows: &[u32]) -> Vec<u32> {
        let k = rows.len();
        let total = 1u64 << k;
        let mut codewords = Vec::with_capacity(total as usize);
        let mut cw: u32 = 0;
        codewords.push(cw);
        for msg in 1..total {
            let changed_bit = msg.trailing_zeros() as usize;
            cw ^= rows[changed_bit];
            codewords.push(cw);
        }
        codewords
    }

    /// First `k` monomials over `m` variables, by degree then
    /// lexicographically, as bitmasks: bit i is set when x\_i is a factor.
    fn enumerate_monomials(m: usize, k: usize) -> Vec<u32> {
        let mut monomials = Vec::with_capacity(k);

        for degree in 0..=m {
            let combos = Self::combinations(m, degree);
            for combo in combos {
                if monomials.len() >= k {
                    return monomials;
                }
                monomials.push(combo);
            }
        }

        monomials
    }

    /// Returns all `degree`-element subsets of {0, 1, ..., m-1} as bitmasks,
    /// in lexicographic order.
    fn combinations(m: usize, degree: usize) -> Vec<u32> {
        let mut result = Vec::new();
        if degree == 0 {
            result.push(0u32); // constant monomial
            return result;
        }
        if degree > m {
            return result;
        }
        Self::combinations_helper(m, degree, 0, 0, &mut result);
        result
    }

    fn combinations_helper(
        m: usize,
        remaining: usize,
        start: usize,
        current: u32,
        result: &mut Vec<u32>,
    ) {
        if remaining == 0 {
            result.push(current);
            return;
        }
        if start + remaining > m {
            return;
        }
        for i in start..m {
            Self::combinations_helper(m, remaining - 1, i + 1, current | (1 << i), result);
        }
    }

    /// Evaluates a monomial (given as a variable bitmask) at a point of GF(2)^m.
    ///
    /// The point is encoded as an integer where bit i is the value of variable x\_i.
    fn evaluate_monomial(monomial: &u32, point: usize, _m: usize) -> bool {
        let mono = *monomial as usize;
        (point & mono) == mono
    }

    /// Row-reduces `g` and moves the pivot columns first, giving [I_k | P] in
    /// a permuted coordinate order, and computes H = [P^T | I_r].
    fn systematic_form(g: BitMatrix) -> (BitMatrix, BitMatrix) {
        let (k, n) = (g.rows(), g.cols());
        let r = n - k;
        let reduction = g.rref_with_metadata();
        drop(g);
        assert_eq!(reduction.rank, k, "Generator matrix must have rank k = {k}");
        let (work, pivot_cols) = (reduction.matrix, reduction.pivot_cols);

        let non_pivot_cols: Vec<usize> = (0..n).filter(|c| !pivot_cols.contains(c)).collect();
        assert_eq!(non_pivot_cols.len(), r);

        let mut g_sys = BitMatrix::zeros(k, n);
        for row in 0..k {
            for (new_col, &old_col) in pivot_cols.iter().enumerate() {
                g_sys.set(row, new_col, work.get(row, old_col));
            }
            for (idx, &old_col) in non_pivot_cols.iter().enumerate() {
                g_sys.set(row, k + idx, work.get(row, old_col));
            }
        }

        let mut h = BitMatrix::zeros(r, n);
        for i in 0..r {
            for j in 0..k {
                h.set(i, j, g_sys.get(j, k + i));
            }
            h.set(i, k + i, true);
        }

        (g_sys, h)
    }

    /// Exact minimum distance over all 2^k codewords, by Gray-code stepping.
    #[cfg(test)]
    fn compute_dmin_exhaustive(code: &DrmCode) -> usize {
        let k = code.k();
        let n = code.n();
        let g = code.inner.generator();

        assert!(n <= 32, "compute_dmin_exhaustive only supports n <= 32");
        let row_words: Vec<u32> = (0..k)
            .map(|row| {
                let mut w = 0u32;
                for col in 0..n {
                    if g.get(row, col) {
                        w |= 1u32 << col;
                    }
                }
                w
            })
            .collect();

        let total = 1u64 << k;
        let mut dmin = n + 1;

        let mut cw: u32 = 0;
        for msg in 1..total {
            // The bit that changes in Gray code step msg is the position of
            // the lowest set bit of msg.
            let changed_bit = msg.trailing_zeros() as usize;
            cw ^= row_words[changed_bit];
            let w = cw.count_ones() as usize;
            if w < dmin {
                dmin = w;
                if dmin <= 1 {
                    return dmin;
                }
            }
        }
        dmin
    }
}

impl CanonicalBlockCode for DrmCode {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Self::Symbol {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        DrmCode::k(self)
    }

    fn n(&self) -> usize {
        DrmCode::n(self)
    }
}

impl BlockEncoder for DrmCode {
    fn encode_into(&self, message: &BitVec, codeword: &mut BitVec) -> Result<(), CodeError> {
        self.inner.encode_into(message, codeword)
    }
}

impl GeneratorMatrixAccess for DrmCode {
    type GeneratorMatrix = BitMatrix;

    fn generator_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        self.inner.generator_matrix_into(out)
    }

    fn is_systematic(&self) -> Result<bool, CodeError> {
        Ok(true)
    }
}

impl ParityCheckMatrixAccess for DrmCode {
    type ParityCheckMatrix = BitMatrix;

    fn parity_check_columns_into(
        &self,
        columns: &crate::transform::CoordinateMap,
        out: &mut Self::ParityCheckMatrix,
    ) -> Result<(), CodeError> {
        self.inner.parity_check_columns_into(columns, out)
    }

    fn parity_check_matrix_into(&self, out: &mut BitMatrix) -> Result<(), CodeError> {
        self.inner.parity_check_matrix_into(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "2^m overflows usize")]
    fn new_rejects_a_length_above_usize() {
        DrmCode::new(usize::BITS as usize + 3, 4);
    }

    #[test]
    fn extended_rm_reports_why_it_builds_no_code() {
        assert_eq!(DrmCode::extended_rm(5, 4).unwrap().n(), 32);
        for variables in [6, 64, 67, usize::MAX] {
            assert_eq!(
                DrmCode::extended_rm(variables, 4).err(),
                Some(ExtendedRmError::TooManyVariables {
                    variables,
                    limit: 5
                })
            );
        }
        // No binary (8, 5) code has minimum distance 4.
        assert_eq!(
            DrmCode::extended_rm(3, 5).err(),
            Some(ExtendedRmError::DistanceUnreached {
                requested: 5,
                found: 4,
                minimum_distance: 4
            })
        );
    }

    #[test]
    fn systematic_form_orders_pivots_then_non_pivots() {
        for n in [7, 63, 64, 65] {
            let mut generator = BitMatrix::zeros(3, n);
            let rows: [&[usize]; 3] = [&[3, 4, n - 2], &[1, 2, 3, n - 1], &[n - 2, n - 1]];
            for (row, cols) in rows.into_iter().enumerate() {
                for &col in cols {
                    generator.set(row, col, true);
                }
            }

            let (systematic, _) = DrmCode::systematic_form(generator);
            let expected: [&[usize]; 3] = [&[0, 4, 5], &[1, 5, n - 1], &[2, n - 1]];
            for (row, cols) in expected.into_iter().enumerate() {
                let actual: Vec<_> = (0..n).filter(|&col| systematic.get(row, col)).collect();
                assert_eq!(actual, cols, "width {n}, row {row}");
            }
        }
    }

    #[test]
    fn systematic_form_handles_empty_and_single_column_matrices() {
        for (generator, parity_check) in [
            (BitMatrix::zeros(0, 0), BitMatrix::zeros(0, 0)),
            (BitMatrix::zeros(0, 1), BitMatrix::identity(1)),
            (BitMatrix::identity(1), BitMatrix::zeros(0, 1)),
        ] {
            assert_eq!(
                DrmCode::systematic_form(generator.clone()),
                (generator, parity_check)
            );
        }
    }

    #[test]
    fn drm_32_21_is_a_reproducible_even_code_of_distance_six() {
        let code = DrmCode::drm_32_21();
        assert_eq!((code.n(), code.k()), (32, 21));
        assert!(code.is_even());
        assert_eq!(DrmCode::compute_dmin_exhaustive(&code), 6);

        let generator = code.generator_matrix().unwrap();
        let product = &generator * &code.parity_check_matrix().unwrap().transpose();
        assert_eq!(product, BitMatrix::zeros(21, 11));
        let rebuilt = DrmCode::extended_rm(5, 21).unwrap();
        assert_eq!(rebuilt.generator_matrix().unwrap(), generator);
    }

    #[test]
    fn test_drm_rm_2_5_is_subcode() {
        let code = DrmCode::new(5, 16);
        assert_eq!(code.n(), 32);
        assert_eq!(code.k(), 16);

        let g = code.generator_matrix().unwrap();
        let h = code.parity_check_matrix().unwrap();
        let h_t = h.transpose();
        let product = &g * &h_t;
        for i in 0..product.rows() {
            for j in 0..product.cols() {
                assert!(!product.get(i, j));
            }
        }
    }

    #[test]
    fn test_drm_rm_1_5() {
        let code = DrmCode::new(5, 6);
        assert_eq!(code.n(), 32);
        assert_eq!(code.k(), 6);
    }

    #[test]
    fn test_monomial_enumeration() {
        let monos = DrmCode::enumerate_monomials(3, 8);
        assert_eq!(monos.len(), 8);
        assert_eq!(monos[0], 0b000); // constant
        assert_eq!(monos[1], 0b001); // x0
        assert_eq!(monos[2], 0b010); // x1
        assert_eq!(monos[3], 0b100); // x2
        assert_eq!(monos[4], 0b011); // x0*x1
        assert_eq!(monos[5], 0b101); // x0*x2
        assert_eq!(monos[6], 0b110); // x1*x2
        assert_eq!(monos[7], 0b111); // x0*x1*x2
    }

    #[test]
    fn test_evaluate_monomial_constant() {
        for point in 0..8 {
            assert!(DrmCode::evaluate_monomial(&0, point, 3));
        }
    }

    #[test]
    fn test_evaluate_monomial_single_var() {
        for point in 0..8 {
            let expected = (point & 1) == 1;
            assert_eq!(DrmCode::evaluate_monomial(&1, point, 3), expected);
        }
    }

    #[test]
    fn test_evaluate_monomial_product() {
        for point in 0..8 {
            let expected = (point & 0b11) == 0b11;
            assert_eq!(DrmCode::evaluate_monomial(&0b11, point, 3), expected);
        }
    }

    #[test]
    fn test_extended_rm_16_11() {
        // RM(2,4) has C(4,0)+C(4,1)+C(4,2) = 11 rows: no extension rows.
        let code = DrmCode::extended_rm(4, 11).unwrap();
        assert_eq!(code.n(), 16);
        assert_eq!(code.k(), 11);
        let g = code.generator_matrix().unwrap();
        let h = code.parity_check_matrix().unwrap();
        let h_t = h.transpose();
        let product = &g * &h_t;
        for i in 0..product.rows() {
            for j in 0..product.cols() {
                assert!(!product.get(i, j), "G*H^T must be zero at ({}, {})", i, j);
            }
        }
    }

    #[test]
    fn test_polar_transform_m3() {
        let g = DrmCode::polar_transform(3);
        assert_eq!(g.len(), 8);

        // Row 0 (0b000): only j=0 has (0&j)==j, so row = 0b00000001 = 1
        assert_eq!(g[0], 1);
        // Row 7 (0b111): all j have (7&j)==j, so row = 0xFF = 255
        assert_eq!(g[7], 0xFF);
        // Row 3 (0b011): j must be subset of {0,1} -> j in {0,1,2,3}
        assert_eq!(g[3], 0x0F);
    }

    #[test]
    fn test_select_rm_base_m5_k21() {
        let g_n = DrmCode::polar_transform(5);
        let (base_rows, threshold, dmin) = DrmCode::select_rm_base(&g_n, 5, 21);
        // RM(2,5): popcount >= 3 gives 16 rows, d_min = 8
        assert_eq!(base_rows.len(), 16);
        assert_eq!(threshold, 3);
        assert_eq!(dmin, 8);
    }
}

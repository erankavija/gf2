//! Seed derivation and matrix fills shared by the gf2-core benchmarks and the
//! reference harnesses under `benchmarks/reference/`, so both sides draw the
//! inputs of a `(tag, op_idx, size_idx, regime_idx)` cell from one seed.
//! `benchmarks/reference/seed_helpers.h` is the C definition of
//! [`splitmix64`] and [`derive_seed`]. [`bench_enabled`] is the opt-in of
//! tests and benchmarks that time the library.

#![allow(dead_code)]

use std::collections::HashMap;

use crate::field::extension::FieldIdentity;
use crate::field::matrix::FieldMatrix;
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::vec::FieldVec;
use crate::gf2m::{Gf2mWide, Gf2mWideConfig};
use crate::gfp::Fp;
use crate::matrix::BitMatrix;
use crate::sparse::SpBitMatrix;
use crate::BitVec;

/// Master seed pinned in `benchmarks/seeds/seed.txt`.
pub const MASTER_SEED: u64 = 0x6F73AC91D31E4A7C;

/// Per-cell time cap, equal to the reference harnesses' `kCellBudgetNs`.
pub const CELL_BUDGET_NS: u64 = 30 * 1_000_000_000;

pub use crate::rng::splitmix64;

/// Whether `GF2_BENCH` opts in to measurement: set to any value but `0`.
pub fn bench_enabled() -> bool {
    matches!(std::env::var("GF2_BENCH"), Ok(value) if value != "0")
}

/// Draws one canonical prime-field coordinate uniformly from `[0, p)`.
/// Masking to the bit width and rejecting values at or above `p` avoids
/// modulo bias, including when `p` is close to `u64::MAX`.
fn sample_prime_coordinate(state: &mut u64, p: u64) -> u64 {
    debug_assert!(p >= 2);
    let bits = u64::BITS - p.leading_zeros();
    let mask = if bits == u64::BITS {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    loop {
        let value = splitmix64(state) & mask;
        if value < p {
            return value;
        }
    }
}

/// Samples uniformly from `[0, bound)` by rejecting the incomplete tail of
/// the 64-bit output range.
fn sample_below(state: &mut u64, bound: u64) -> u64 {
    debug_assert!(bound > 0);
    let range = 1u128 << u64::BITS;
    let limit = range - range % u128::from(bound);
    loop {
        let value = splitmix64(state);
        if u128::from(value) < limit {
            return value % bound;
        }
    }
}

/// Draws one field element from the witness's field using canonical prime
/// coordinates, with coordinate zero first.
fn sample_field_element<F: FieldIdentity>(
    witness: &F,
    degree: usize,
    characteristic: u64,
    state: &mut u64,
) -> F {
    let mut coordinates = Vec::with_capacity(degree);
    for _ in 0..degree {
        coordinates.push(sample_prime_coordinate(state, characteristic));
    }
    witness
        .from_prime_coords(&coordinates)
        .expect("sampled canonical coordinates belong to the witness field")
}

/// Builds an `rows × cols` matrix over the field identified by `witness`,
/// drawing each prime coordinate uniformly without modulo bias.
///
/// Entries are visited in row-major order; within each entry, canonical
/// coordinates are drawn from the constant coordinate upward. Each coordinate
/// uses the sequential SplitMix64 stream initialized by `seed`, a bit-width
/// mask, and rejection of values at or above the characteristic.
/// Generation is sequential, so output does not depend on worker count.
///
/// # Panics
///
/// Panics if the witness rejects coordinates that are in the canonical range,
/// or if the requested matrix cannot be allocated.
pub fn field_matrix_from_seed<F: FieldIdentity>(
    witness: &F,
    rows: usize,
    cols: usize,
    seed: u64,
) -> FieldMatrix<F> {
    let mut state = seed;
    let field_id = witness.field_id();
    let (degree, characteristic) = (field_id.degree(), field_id.characteristic());
    let mut matrix = FieldMatrix::new(rows, cols, witness.zero_like());
    for row in 0..rows {
        for col in 0..cols {
            matrix.set(
                row,
                col,
                sample_field_element(witness, degree, characteristic, &mut state),
            );
        }
    }
    matrix
}

/// Builds an `m × n` matrix over the witness field with rank exactly `rank`.
///
/// The matrix is `L · R` with `L` of shape `m × rank` and `R` of shape
/// `rank × n`: the leading square block of `L` is unit lower triangular, and
/// the leading square block of `R` is unit upper triangular. These pivots make
/// `L` full column rank and `R` full row rank, giving exact rank even over
/// small fields. Seeded random field elements fill every entry of `L` below
/// its diagonal in row-major order over `L`, then every entry of `R` right of
/// its diagonal in row-major order over `R`. Each random element's canonical
/// coordinates are drawn from the SplitMix64 stream initialized by `seed`,
/// from the constant coordinate upward with unbiased rejection sampling.
/// Generation is sequential, so output does not depend on worker count.
///
/// Stores the two factors (`(m + n) · rank` elements) and costs one
/// `m × rank × n` product through [`gemm`](crate::field::matrix::gemm).
///
/// # Panics
///
/// Panics if `rank > min(m, n)`, if the witness rejects valid canonical
/// coordinates, or if the requested matrices cannot be allocated.
pub fn field_matrix_with_rank_from_seed<F: FieldIdentity>(
    witness: &F,
    m: usize,
    n: usize,
    rank: usize,
    seed: u64,
) -> FieldMatrix<F> {
    assert!(rank <= m.min(n), "rank must not exceed min(m, n)");
    let zero = witness.zero_like();
    if rank == 0 {
        return FieldMatrix::new(m, n, zero);
    }
    let field_id = witness.field_id();
    let (degree, characteristic) = (field_id.degree(), field_id.characteristic());
    let one = witness.one_like();
    let mut left = FieldMatrix::new(m, rank, zero.clone());
    let mut right = FieldMatrix::new(rank, n, zero);
    let mut state = seed;

    for row in 0..m {
        for col in 0..rank {
            if row == col {
                left.set(row, col, one.clone());
            } else if row > col {
                left.set(
                    row,
                    col,
                    sample_field_element(witness, degree, characteristic, &mut state),
                );
            }
        }
    }
    for row in 0..rank {
        for col in 0..n {
            if row == col {
                right.set(row, col, one.clone());
            } else if row < col {
                right.set(
                    row,
                    col,
                    sample_field_element(witness, degree, characteristic, &mut state),
                );
            }
        }
    }

    crate::field::matrix::gemm(&left, &right)
}

/// Builds an `rows × cols` sparse matrix with exactly `nonzeros_per_row`
/// nonzeros in every row over the witness field.
///
/// For each row, distinct columns are selected uniformly by partial
/// Fisher–Yates sampling. The selected columns are then visited in ascending
/// order. A sequential SplitMix64 stream initialized by `seed` draws the
/// columns first, then each value uniformly from the nonzero field elements
/// by drawing all canonical coordinates from the constant coordinate upward
/// and rejecting the all-zero vector. Coordinate draws use a bit-width mask
/// and reject values at or above the characteristic.
/// Generation is sequential, so output does not depend on worker count.
///
/// # Panics
///
/// Panics if `nonzeros_per_row > cols`, if `cols` does not fit in `u64`, if
/// the witness rejects valid canonical coordinates, or if storage allocation
/// fails.
pub fn field_sparse_from_seed<F: FieldIdentity>(
    witness: &F,
    rows: usize,
    cols: usize,
    nonzeros_per_row: usize,
    seed: u64,
) -> SparseFieldMatrix<F> {
    assert!(
        nonzeros_per_row <= cols,
        "nonzeros_per_row must not exceed cols"
    );
    let cols_u64 = u64::try_from(cols).expect("cols must fit in u64");
    let field_id = witness.field_id();
    let (degree, characteristic) = (field_id.degree(), field_id.characteristic());
    let mut state = seed;
    let mut triplets = Vec::with_capacity(rows.saturating_mul(nonzeros_per_row));

    for row in 0..rows {
        let mut swaps = HashMap::with_capacity(nonzeros_per_row);
        let mut selected = Vec::with_capacity(nonzeros_per_row);
        for index in 0..nonzeros_per_row {
            let remaining = cols_u64 - index as u64;
            let chosen_index = index + sample_below(&mut state, remaining) as usize;
            let at_index = swaps.get(&index).copied().unwrap_or(index);
            let at_chosen = swaps.get(&chosen_index).copied().unwrap_or(chosen_index);
            swaps.insert(index, at_chosen);
            swaps.insert(chosen_index, at_index);
            selected.push(at_chosen);
        }
        selected.sort_unstable();
        for col in selected {
            let value = loop {
                let candidate = sample_field_element(witness, degree, characteristic, &mut state);
                if !candidate.is_zero() {
                    break candidate;
                }
            };
            triplets.push((row, col, value));
        }
    }

    SparseFieldMatrix::from_triplets(rows, cols, triplets)
}

/// Derives the row seed of a `(tag, op_idx, size_idx, regime_idx)` cell from
/// `master`, as `gf2_bench_derive_seed` does in the C reference.
#[inline]
pub fn derive_seed(master: u64, tag: &str, op_idx: u64, size_idx: u64, regime_idx: u64) -> u64 {
    let mut s = master;
    for b in tag.as_bytes() {
        s ^= u64::from(*b);
        let _ = splitmix64(&mut s);
    }
    s ^= op_idx;
    let _ = splitmix64(&mut s);
    s ^= size_idx;
    let _ = splitmix64(&mut s);
    s ^= regime_idx;
    let _ = splitmix64(&mut s);
    splitmix64(&mut s)
}

/// `rows × cols` matrix whose `(i, j)` element is the `(i*cols + j + 1)`-th
/// SplitMix64 output of `seed` reduced modulo `P`. Compiles only for
/// `2 <= P <= 2^63` (const assertion of [`Fp`]).
pub fn fp_matrix_from_seed<const P: u64>(
    rows: usize,
    cols: usize,
    seed: u64,
) -> FieldMatrix<Fp<P>> {
    let mut st = seed;
    let mut m = FieldMatrix::<Fp<P>>::zeros(rows, cols);
    for r in 0..rows {
        for c in 0..cols {
            let raw = splitmix64(&mut st);
            m.set(r, c, Fp::<P>::new(raw % P));
        }
    }
    m
}

/// Length-`n` vector of successive SplitMix64 outputs of `seed` reduced
/// modulo `P`. Compiles only for `2 <= P <= 2^63` (const assertion of
/// [`Fp`]).
pub fn fp_vec_from_seed<const P: u64>(n: usize, seed: u64) -> FieldVec<Fp<P>> {
    let mut st = seed;
    (0..n)
        .map(|_| Fp::<P>::new(splitmix64(&mut st) % P))
        .collect()
}

/// `rows × cols` matrix of successive SplitMix64 outputs of `seed` in
/// row-major order, each masked to its `C::M` low bits.
pub fn gf2m_wide_1_matrix_from_seed<C: Gf2mWideConfig<1>>(
    rows: usize,
    cols: usize,
    seed: u64,
) -> FieldMatrix<Gf2mWide<1, C>> {
    let mask: u64 = if C::M >= 64 {
        u64::MAX
    } else {
        (1u64 << C::M) - 1
    };
    let mut st = seed;
    let mut m = FieldMatrix::<Gf2mWide<1, C>>::zeros(rows, cols);
    for r in 0..rows {
        for c in 0..cols {
            let raw = splitmix64(&mut st);
            m.set(r, c, Gf2mWide::<1, C>::new([raw & mask]));
        }
    }
    m
}

/// Length-`n` vector of successive SplitMix64 outputs of `seed`, each masked
/// to its `C::M` low bits.
pub fn gf2m_wide_1_vec_from_seed<C: Gf2mWideConfig<1>>(
    n: usize,
    seed: u64,
) -> FieldVec<Gf2mWide<1, C>> {
    let mask: u64 = if C::M >= 64 {
        u64::MAX
    } else {
        (1u64 << C::M) - 1
    };
    let mut st = seed;
    (0..n)
        .map(|_| Gf2mWide::<1, C>::new([splitmix64(&mut st) & mask]))
        .collect()
}

const RANK_DEF_L_SALT: u64 = 0xA5A5_A5A5_A5A5_A5A5;
const RANK_DEF_R_SALT: u64 = 0x5A5A_5A5A_5A5A_5A5A;

/// `m × n` matrix of rank at most `r`: the product `L · R` of the `m × r` and
/// `r × n` fills of [`fp_matrix_from_seed`] under two salts of `seed`.
/// Compiles only for `2 <= P <= 2^63` (const assertion of [`Fp`]).
pub fn fp_rank_deficient_from_seed<const P: u64>(
    m: usize,
    n: usize,
    r: usize,
    seed: u64,
) -> FieldMatrix<Fp<P>> {
    let l = fp_matrix_from_seed::<P>(m, r, seed ^ RANK_DEF_L_SALT);
    let rmat = fp_matrix_from_seed::<P>(r, n, seed ^ RANK_DEF_R_SALT);
    crate::field::matrix::gemm(&l, &rmat)
}

/// `m × n` matrix of rank at most `r`, built as
/// [`fp_rank_deficient_from_seed`] builds its product.
pub fn gf2m_wide_1_rank_deficient_from_seed<C: Gf2mWideConfig<1>>(
    m: usize,
    n: usize,
    r: usize,
    seed: u64,
) -> FieldMatrix<Gf2mWide<1, C>> {
    let l = gf2m_wide_1_matrix_from_seed::<C>(m, r, seed ^ RANK_DEF_L_SALT);
    let rmat = gf2m_wide_1_matrix_from_seed::<C>(r, n, seed ^ RANK_DEF_R_SALT);
    crate::field::matrix::gemm(&l, &rmat)
}

/// Packed GF(2) matrix filled by [`BitMatrix::random_seeded`] using `StdRng`.
pub fn bitmatrix_from_seed(m: usize, n: usize, seed: u64) -> BitMatrix {
    BitMatrix::random_seeded(m, n, seed)
}

/// Uniform `n`-bit vector determined by `seed`.
pub fn bitvec_from_seed(n: usize, seed: u64) -> BitVec {
    BitVec::random_seeded(n, seed)
}

/// `m × n` matrix over GF(2) of rank at most `r`, built as
/// [`fp_rank_deficient_from_seed`] builds its product.
pub fn bitmatrix_rank_deficient_from_seed(m: usize, n: usize, r: usize, seed: u64) -> BitMatrix {
    let l = bitmatrix_from_seed(m, r, seed ^ RANK_DEF_L_SALT);
    let rmat = bitmatrix_from_seed(r, n, seed ^ RANK_DEF_R_SALT);
    crate::alg::m4rm::multiply(&l, &rmat)
}

/// `m × n` sparse matrix over GF(2): one SplitMix64 draw of `seed` per cell
/// in row-major order, the cell set when the draw is below
/// `(density · 2^64) as u64`. The cast saturates: `density <= 0` or NaN sets
/// no cell, and `density >= 1` sets every cell whose draw is not `u64::MAX`.
pub fn bitmatrix_sparse_from_seed(m: usize, n: usize, density: f64, seed: u64) -> SpBitMatrix {
    let mut st = seed;
    let mut dense = BitMatrix::zeros(m, n);
    let threshold = (density * (u64::MAX as f64 + 1.0)) as u64;
    for r in 0..m {
        for c in 0..n {
            if splitmix64(&mut st) < threshold {
                dense.set(r, c, true);
            }
        }
    }
    SpBitMatrix::from_dense(&dense)
}

/// One data row of the CSV schema in `benchmarks/README.md`, without its
/// `lib` column.
pub struct CsvRow<'a> {
    /// Operation tag (`"fgemm"`, `"pluq"`, `"echelon"`, `"invert"`, `"solve"`, `"charpoly"`, `"spmv"`, …).
    pub operation: &'a str,
    /// Field label (e.g. `"Fp_M31"`, `"Gf2m8"`).
    pub field: &'a str,
    /// Output / input row count.
    pub m: usize,
    /// Inner / shared dimension.
    pub k: usize,
    /// Output column count.
    pub n: usize,
    /// `"uniform"` or `"deficient"`.
    pub rank_regime: &'a str,
    /// Per-cell row seed (output of [`derive_seed`]).
    pub seed: u64,
    /// Mean wall-clock nanoseconds per iteration.
    pub wall_ns: u64,
    /// Op count per second, as [`tput`] computes it.
    pub throughput_ops: f64,
}

/// `rows × cols` sparse matrix: one SplitMix64 draw of `seed_val` per cell in
/// row-major order under the threshold of [`bitmatrix_sparse_from_seed`]; a
/// cell below it takes the next draw reduced into `1..P`. Compiles only for
/// `2 <= P <= 2^63` (const assertion of [`Fp`]).
pub fn fp_sparse_from_seed<const P: u64>(
    rows: usize,
    cols: usize,
    density: f64,
    seed_val: u64,
) -> SparseFieldMatrix<Fp<P>> {
    let mut st = seed_val;
    let mut m = FieldMatrix::<Fp<P>>::zeros(rows, cols);
    let threshold = (density * (u64::MAX as f64 + 1.0)) as u64;
    for r in 0..rows {
        for c in 0..cols {
            let draw = splitmix64(&mut st);
            if draw < threshold {
                let v_raw = splitmix64(&mut st);
                // Avoid zero so the included cell shows up in CSR.
                let v = (v_raw % (P - 1)) + 1;
                m.set(r, c, Fp::<P>::new(v));
            }
        }
    }
    SparseFieldMatrix::from_dense(&m)
}

/// [`fp_sparse_from_seed`] over `Gf2mWide<1, C>`: a cell below the threshold
/// takes the next draw masked to its `C::M` low bits, with 0 replaced by 1.
pub fn gf2m_wide_1_sparse_from_seed<C: Gf2mWideConfig<1>>(
    rows: usize,
    cols: usize,
    density: f64,
    seed_val: u64,
) -> SparseFieldMatrix<Gf2mWide<1, C>> {
    let mask: u64 = if C::M >= 64 {
        u64::MAX
    } else {
        (1u64 << C::M) - 1
    };
    let mut st = seed_val;
    let mut m = FieldMatrix::<Gf2mWide<1, C>>::zeros(rows, cols);
    let threshold = (density * (u64::MAX as f64 + 1.0)) as u64;
    for r in 0..rows {
        for c in 0..cols {
            let draw = splitmix64(&mut st);
            if draw < threshold {
                let v_raw = splitmix64(&mut st) & mask;
                let v = if v_raw == 0 { 1 } else { v_raw };
                m.set(r, c, Gf2mWide::<1, C>::new([v]));
            }
        }
    }
    SparseFieldMatrix::from_dense(&m)
}

/// Op count `n³` of a square `n × n` factorisation.
#[inline]
pub fn ops_cubic(n: usize) -> f64 {
    let nf = n as f64;
    nf * nf * nf
}

/// Op count `2 · m · k · n` of an `m × k × n` gemm.
#[inline]
pub fn ops_gemm(m: usize, k: usize, n: usize) -> f64 {
    2.0 * (m as f64) * (k as f64) * (n as f64)
}

/// Op count `n⁴` of a square `n × n` operation of that order.
#[inline]
pub fn ops_quartic(n: usize) -> f64 {
    let nf = n as f64;
    nf * nf * nf * nf
}

/// `ops` per second; infinite when `wall_ns == 0`.
#[inline]
pub fn tput(ops: f64, wall_ns: u64) -> f64 {
    if wall_ns == 0 {
        return f64::INFINITY;
    }
    ops / ((wall_ns as f64) * 1.0e-9)
}

/// Formats `row` under [`CSV_HEADER`] with `lib = "gf2"`.
pub fn format_csv_row(row: &CsvRow<'_>) -> String {
    format!(
        "gf2,{op},{field},{m},{k},{n},{regime},{seed},{wall_ns},{tput:.6e}\n",
        op = row.operation,
        field = row.field,
        m = row.m,
        k = row.k,
        n = row.n,
        regime = row.rank_regime,
        seed = row.seed,
        wall_ns = row.wall_ns,
        tput = row.throughput_ops,
    )
}

/// Header row of the CSV schema in `benchmarks/README.md`.
pub const CSV_HEADER: &str = "lib,operation,field,m,k,n,rank_regime,seed,wall_ns,throughput_ops\n";

#[cfg(test)]
#[test]
fn bitmatrix_fill_differs_from_m4ri_low_bit_stream() {
    let mut state = MASTER_SEED;
    let mut reference = BitMatrix::zeros(2, 65);
    for r in 0..reference.rows() {
        for c in 0..reference.cols() {
            reference.set(r, c, splitmix64(&mut state) & 1 == 1);
        }
    }
    assert_ne!(bitmatrix_from_seed(2, 65, MASTER_SEED), reference);
}

#[cfg(test)]
mod seeded_field_matrix_tests {
    use super::*;
    use crate::field::extension::FieldIdentity;
    use crate::field::FiniteField;
    use crate::field::{ConstField, FieldPoly};
    use crate::gfp::Fp;
    use crate::gfpn::quotient::{ConstGf125, ConstGf81, Gf125QuotientConfig, Gf9};
    use crate::gfpn::{
        ConstQuotient, CubicExt, ExtConfig, QuadraticExt, QuotientElement, QuotientField,
    };

    struct QuadraticSeedConfig;

    impl ExtConfig for QuadraticSeedConfig {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    type SeedQuadratic = QuadraticExt<QuadraticSeedConfig>;

    struct CubicSeedConfig;

    impl ExtConfig for CubicSeedConfig {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    type SeedCubic = CubicExt<CubicSeedConfig>;
    type SeedConstQuotient = ConstQuotient<3, Gf125QuotientConfig>;

    fn nested_quotient_witness() -> QuotientElement<Gf9> {
        let field = ConstGf81::runtime_field().expect("test quotient config is irreducible");
        field
            .element(vec![Gf9::zero()])
            .expect("zero is a valid quotient element")
    }

    fn fnv_feed(hash: &mut u64, value: u64) {
        for byte in value.to_le_bytes() {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }

    fn canonical_digest<F: FieldIdentity>(matrix: &FieldMatrix<F>) -> u64 {
        let mut hash = 0xCBF2_9CE4_8422_2325;
        fnv_feed(&mut hash, matrix.rows() as u64);
        fnv_feed(&mut hash, matrix.cols() as u64);
        for row in 0..matrix.rows() {
            for col in 0..matrix.cols() {
                let mut coordinates = Vec::new();
                matrix.get(row, col).write_prime_coords(&mut coordinates);
                for coordinate in coordinates {
                    fnv_feed(&mut hash, coordinate);
                }
            }
        }
        hash
    }

    fn assert_extension_coordinates<F: FieldIdentity>(witness: &F) {
        let matrix = field_matrix_from_seed(witness, 5, 4, 0xBADC_0FFE_1234_5678);
        assert!((0..matrix.rows()).any(|row| {
            (0..matrix.cols()).any(|col| {
                let mut coordinates = Vec::new();
                matrix.get(row, col).write_prime_coords(&mut coordinates);
                coordinates
                    .iter()
                    .skip(1)
                    .any(|&coordinate| coordinate != 0)
            })
        }));
    }

    #[test]
    fn dense_shapes_cover_word_boundaries_and_extension_coordinates() {
        let witness = SeedQuadratic::zero();
        for dimension in [0, 1, 63, 64, 65] {
            let tall = field_matrix_from_seed(&witness, dimension, 1, 17);
            let wide = field_matrix_from_seed(&witness, 1, dimension, 17);
            let sparse_count = if dimension == 0 { 0 } else { 1 };
            let sparse = field_sparse_from_seed(&witness, dimension, dimension, sparse_count, 17);
            assert_eq!(tall.shape(), (dimension, 1));
            assert_eq!(wide.shape(), (1, dimension));
            assert_eq!(sparse.shape(), (dimension, dimension));
            assert_eq!(sparse.nnz(), dimension * sparse_count);
        }
        assert_extension_coordinates(&witness);
        assert_extension_coordinates(&SeedCubic::zero());
        assert_extension_coordinates(&SeedConstQuotient::zero());
        assert_extension_coordinates(&nested_quotient_witness());
    }

    #[test]
    fn prescribed_rank_is_exact_for_small_fields_and_tiny_shapes() {
        let witness = SeedQuadratic::zero();
        for m in 0..=4 {
            for n in 0..=4 {
                for rank in 0..=m.min(n) {
                    let matrix = field_matrix_with_rank_from_seed(&witness, m, n, rank, 91);
                    assert_eq!(matrix.rank(), rank, "shape=({m},{n}), rank={rank}");
                }
            }
        }

        let witness = ConstGf125::zero();
        for (m, n) in [(0, 0), (0, 2), (2, 0), (1, 1), (2, 3), (4, 4)] {
            for rank in 0..=m.min(n) {
                let matrix = field_matrix_with_rank_from_seed(&witness, m, n, rank, 0x1234);
                assert_eq!(matrix.rank(), rank, "GF(5^3), shape=({m},{n}), rank={rank}");
            }
        }

        let witness = nested_quotient_witness();
        for rank in 0..=2 {
            let matrix = field_matrix_with_rank_from_seed(&witness, 3, 2, rank, 0x4321);
            assert_eq!(matrix.rank(), rank, "runtime quotient rank={rank}");
        }
    }

    #[test]
    fn sparse_rows_have_distinct_columns_and_nonzero_values() {
        let witness = nested_quotient_witness();
        let matrix = field_sparse_from_seed(&witness, 8, 13, 7, 0xCAFE_BABE);
        assert_eq!(
            matrix,
            field_sparse_from_seed(&witness, 8, 13, 7, 0xCAFE_BABE)
        );
        assert_eq!(matrix.shape(), (8, 13));
        assert_eq!(matrix.nnz(), 56);
        for row in 0..matrix.rows() {
            let entries: Vec<_> = matrix.row_iter(row).collect();
            assert_eq!(entries.len(), 7);
            assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
            for (_, value) in entries {
                assert!(!value.is_zero());
            }
        }
    }

    #[test]
    #[should_panic(expected = "nonzeros_per_row must not exceed cols")]
    fn sparse_rejects_more_entries_than_columns() {
        let _ = field_sparse_from_seed(&SeedQuadratic::zero(), 2, 1, 2, 3);
    }

    #[test]
    fn sixty_two_bit_prime_base_uses_full_extension_coordinates() {
        const P62: u64 = 4_611_686_018_427_387_847;
        let field = QuotientField::new(
            Fp::<P62>::zero(),
            FieldPoly::new(vec![Fp::new(2), Fp::new(1), Fp::new(1)]),
        )
        .expect("t^2 + t + 2 is irreducible over the specified p62");
        let witness = field
            .element(vec![Fp::<P62>::zero()])
            .expect("zero is a valid quotient element");
        assert_extension_coordinates(&witness);
    }

    #[test]
    fn canonical_coordinate_digests_pin_each_carrier() {
        let quadratic = field_matrix_from_seed(&SeedQuadratic::zero(), 2, 3, 0x1234_5678_9ABC_DEF0);
        let cubic = field_matrix_from_seed(&SeedCubic::zero(), 2, 3, 0x1234_5678_9ABC_DEF0);
        let constant =
            field_matrix_from_seed(&SeedConstQuotient::zero(), 2, 3, 0x1234_5678_9ABC_DEF0);
        let nested =
            field_matrix_from_seed(&nested_quotient_witness(), 2, 3, 0x1234_5678_9ABC_DEF0);
        assert_eq!(canonical_digest(&quadratic), 0x5AF5_A994_A069_47E4);
        assert_eq!(canonical_digest(&cubic), 0x37CC_6500_1C2A_3D86);
        assert_eq!(canonical_digest(&constant), 0x46F9_47FE_BE4D_7CA4);
        assert_eq!(canonical_digest(&nested), 0xDAF1_74EE_3562_4967);
        assert_eq!(
            field_matrix_with_rank_from_seed(&nested_quotient_witness(), 4, 5, 2, 0x5555),
            field_matrix_with_rank_from_seed(&nested_quotient_witness(), 4, 5, 2, 0x5555)
        );
    }
}

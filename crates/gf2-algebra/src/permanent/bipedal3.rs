//! F_3 permanents of order at most 63 on one packed bipedal word: the scalar
//! kernel, and the batched entry point that evaluates up to four matrices in
//! the lanes of one AVX2 Gray walk when AVX2 is detected.

use gf2_core::gfp::Fp;

use super::pack_singleword_columns;
use crate::gray::gray_code_iter;
use crate::packed::bipedal3::{Bipedal3, Bipedal3Matrix};
use crate::packed::PackedField;

/// AVX2 function bundle for F_3 bipedal operations, detected once per process,
/// or `None` if AVX2 is absent at runtime.
#[cfg(feature = "simd")]
#[inline]
fn maybe_bipedal_avx2() -> Option<gf2_kernels_simd::bipedal::BipedalAvx2Fns> {
    #[cfg(test)]
    AVX2_DETECTION_PROBES.with(|probes| probes.set(probes.get() + 1));
    static FNS: std::sync::OnceLock<Option<gf2_kernels_simd::bipedal::BipedalAvx2Fns>> =
        std::sync::OnceLock::new();
    *FNS.get_or_init(gf2_kernels_simd::bipedal::detect)
}

type Permanent4KernelFn = fn(&[[u64; 4]], &[[u64; 4]]) -> [u64; 4];

#[cfg(test)]
std::thread_local! {
    static AVX2_DETECTION_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Compute the permanent of an `n × n` matrix over `F_3` for `n ≤ 63`.
///
/// The scalar kernel runs even when AVX2 is available.
///
/// The permanent of an `n × n` matrix `A` over `F_3` is:
///
/// ```text
/// perm(A) = sum over all permutations sigma of prod_{i=0}^{n-1} A[i, sigma(i)]
/// ```
///
/// Evaluated via Ryser's inclusion-exclusion formula in Gray-code order
/// (see `permanent_ryser` for the generic version):
///
/// ```text
/// perm(A) = (-1)^n * sum_{S ⊆ [n], S ≠ ∅} (-1)^|S| * prod_{i=0}^{n-1} sum_{j ∈ S} A[i,j]
/// ```
///
/// The column sum is one Bipedal3 word, so each Gray-code step is one
/// Bipedal3 add or sub followed by a bipedal-multiplication-tree fold of the
/// `n` active lanes.
///
/// # Panics
///
/// Panics if `mat.rows() != mat.cols()` (matrix must be square).
///
/// Panics if `mat.cols() > 63`: the walk visits `2^n - 1` subsets.
///
/// # Complexity
///
/// `O(n · 2^n)` field operations over `Fp<3>`:
/// - Matrix prep: `O(n^2)` one-time lane-by-lane column extraction.
/// - Gray walk: `2^n - 1` steps, each with 1 `Bipedal3::add` or `sub`
///   (6 word-level bitwise ops) plus 1 `Bipedal3::fold_mul_first_n`
///   (~6 halving steps, 2 word ops each).
/// - Space: `O(n)` extra (the `columns` Vec plus one `Bipedal3` col-sum word).
pub fn permanent_bipedal3(mat: &Bipedal3Matrix) -> Fp<3> {
    let n = mat.cols();
    assert_eq!(
        mat.rows(),
        n,
        "permanent_bipedal3: matrix must be square (rows={}, cols={})",
        mat.rows(),
        n
    );
    assert!(
        n <= 63,
        "permanent_bipedal3: order must satisfy n <= 63; got n = {n}"
    );

    // Edge case: the 0×0 matrix has exactly one permutation (the empty
    // one), whose product over an empty index set is the vacuous product 1.
    if n == 0 {
        return Fp::<3>::new(1);
    }

    if has_zero_row(mat) {
        return Fp::<3>::new(0);
    }

    let columns = pack_singleword_columns(n, |j| mat.col(j));

    // Lane i of col_sum holds sum_{j ∈ S} A[i,j] mod 3; lanes n..63 stay 0.
    let mut col_sum = Bipedal3::zero();

    let mut total = Fp::<3>::new(0);
    let mut subset_size: usize = 0;

    // parity +1: column `flip` entered S; -1: it left.
    for (flip, parity) in gray_code_iter(n) {
        if parity == 1 {
            subset_size += 1;
            col_sum = col_sum.add(columns[flip]);
        } else {
            subset_size -= 1;
            col_sum = col_sum.sub(columns[flip]);
        }

        let term = col_sum.fold_mul_first_n(n);

        // Ryser sign: (-1)^|S|.
        if subset_size % 2 == 1 {
            total = total - term;
        } else {
            total += term;
        }
    }

    // Apply the outer (-1)^n factor from Ryser's formula.
    if n % 2 == 1 {
        -total
    } else {
        total
    }
}

/// Compute the permanents of one to four equally sized matrices over F_3.
///
/// On AVX2 hosts with the `simd` feature enabled, the four matrix words are
/// packed into the 64-bit lanes of one YMM register and evaluated together by
/// the [`gf2_kernels_simd::bipedal::Bipedal3x4`] Gray-walk kernel. Missing
/// lanes in a partial batch are zero-padded and omitted from the returned
/// vector. On other hosts the function safely evaluates each matrix with
/// [`permanent_bipedal3`].
///
/// The `hip` feature's `gpu::permanent_bipedal3_batch` evaluates a batch of any
/// length on the GPU and returns a `Result`.
///
/// All matrices must be square and have the same dimension `n <= 63`. The
/// `0 x 0` permanent is supported and equals one for every matrix in the
/// batch. Results preserve input order.
///
/// # Panics
///
/// Panics if the slice is empty or contains more than four matrices, if a
/// matrix is not square, if dimensions differ within the batch, or if
/// `n > 63`.
///
/// # Complexity
///
/// `O(n * 2^n)` work. AVX2 evaluates up to four matrices in that one walk;
/// the fallback performs one scalar walk per matrix. Packing uses `O(4n)`
/// additional words.
pub fn permanent_bipedal3_batch(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
    let kernel: Option<Permanent4KernelFn> = {
        #[cfg(feature = "simd")]
        {
            maybe_bipedal_avx2().map(|fns| fns.permanent4_fn)
        }
        #[cfg(not(feature = "simd"))]
        {
            None
        }
    };
    permanent_bipedal3_batch_with_kernel(matrices, kernel)
}

fn permanent_bipedal3_batch_with_kernel(
    matrices: &[Bipedal3Matrix],
    kernel: Option<Permanent4KernelFn>,
) -> Vec<Fp<3>> {
    assert!(
        !matrices.is_empty(),
        "permanent_bipedal3_batch: matrices must not be empty"
    );
    assert!(
        matrices.len() <= 4,
        "permanent_bipedal3_batch: at most four matrices are supported; got {}",
        matrices.len()
    );
    let n = matrices[0].cols();
    for (index, matrix) in matrices.iter().enumerate() {
        assert_eq!(
            matrix.rows(),
            matrix.cols(),
            "permanent_bipedal3_batch: matrix[{index}] must be square (rows={}, cols={})",
            matrix.rows(),
            matrix.cols()
        );
        assert_eq!(
            matrix.cols(),
            n,
            "permanent_bipedal3_batch: matrix[{index}] has dimension {}, expected {n}",
            matrix.cols()
        );
    }
    assert!(
        n <= 63,
        "permanent_bipedal3_batch: order must satisfy n <= 63; got n = {n}"
    );

    let Some(kernel) = kernel else {
        return matrices.iter().map(permanent_bipedal3).collect();
    };

    // A zero row makes the permanent identically zero. Remove such matrices
    // before SIMD packing, then scatter the active-lane results back into the
    // original input order.
    let active: Vec<_> = matrices
        .iter()
        .enumerate()
        .filter(|(_, matrix)| !has_zero_row(matrix))
        .collect();
    let mut results = vec![Fp::<3>::new(0); matrices.len()];
    if active.is_empty() {
        return results;
    }

    let packed: Vec<_> = active
        .iter()
        .map(|(_, matrix)| pack_singleword_columns(n, |j| matrix.col(j)))
        .collect();
    let mut columns_mag = vec![[0u64; 4]; n];
    let mut columns_sgn = vec![[0u64; 4]; n];
    for (lane, matrix_columns) in packed.iter().enumerate() {
        for (column, value) in matrix_columns.iter().copied().enumerate() {
            (columns_mag[column][lane], columns_sgn[column][lane]) = value.to_raw();
        }
    }
    let lane_results = kernel(&columns_mag, &columns_sgn);
    for (lane, (input_index, _)) in active.iter().enumerate() {
        results[*input_index] = Fp::<3>::new(lane_results[lane]);
    }
    results
}

#[inline]
fn has_zero_row(mat: &Bipedal3Matrix) -> bool {
    (0..mat.rows()).any(|row| (0..mat.cols()).all(|column| mat.get(row, column).value() == 0))
}

/// Compute the permanent of an `n × n` matrix over `F_3` using the AVX2
/// bipedal batch kernel for the per-step column-sum add/sub.
///
/// SIMD variant of [`permanent_bipedal3`]: each Gray-code add/sub
/// step goes through the batch kernel in `fns`, with the single column-sum
/// word zero-padded into a 4-element `u64` buffer. This function exists to
/// exercise and cross-check the single-matrix kernel.
///
/// # Panics
///
/// Panics if `mat.rows() != mat.cols()` or `mat.cols() > 63`.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "simd")]
/// # {
/// use gf2_algebra::packed::Bipedal3Matrix;
/// use gf2_algebra::permanent::bipedal3::permanent_bipedal3_singleword_simd;
/// use gf2_core::gfp::Fp;
/// use gf2_kernels_simd::bipedal::detect;
///
/// // 2x2 identity over F_3: permanent = 1. On non-AVX2 hosts this direct
/// // kernel call is skipped; `permanent_bipedal3` selects scalar on every
/// // host for a single matrix.
/// if let Some(fns) = detect() {
///     let id: Vec<Fp<3>> = vec![
///         Fp::<3>::new(1), Fp::<3>::new(0),
///         Fp::<3>::new(0), Fp::<3>::new(1),
///     ];
///     let m = Bipedal3Matrix::from_row_major(2, 2, &id);
///     assert_eq!(permanent_bipedal3_singleword_simd(&m, &fns), Fp::<3>::new(1));
/// }
/// # }
/// ```
///
/// # Complexity
///
/// `O(n · 2^n)` field operations.
#[cfg(feature = "simd")]
pub fn permanent_bipedal3_singleword_simd(
    mat: &Bipedal3Matrix,
    fns: &gf2_kernels_simd::bipedal::BipedalAvx2Fns,
) -> Fp<3> {
    let n = mat.cols();
    assert_eq!(
        mat.rows(),
        n,
        "permanent_bipedal3_singleword_simd: matrix must be square (rows={}, cols={})",
        mat.rows(),
        n
    );
    assert!(
        n <= 63,
        "permanent_bipedal3_singleword_simd: order must satisfy n <= 63; got n = {n}"
    );

    if n == 0 {
        return Fp::<3>::new(1);
    }

    if has_zero_row(mat) {
        return Fp::<3>::new(0);
    }

    let columns = pack_singleword_columns(n, |j| mat.col(j));

    let mut col_sum = Bipedal3::zero();

    let mut total = Fp::<3>::new(0);
    let mut subset_size: usize = 0;

    // Index 0 of each buffer carries the active word; indices 1..3 stay zero.
    let mut buf_sum_mag = [0u64; 4];
    let mut buf_sum_sgn = [0u64; 4];
    let mut buf_col_mag = [0u64; 4];
    let mut buf_col_sgn = [0u64; 4];
    let mut out_mag = [0u64; 4];
    let mut out_sgn = [0u64; 4];

    for (flip, parity) in gray_code_iter(n) {
        let col = columns[flip];
        (buf_col_mag[0], buf_col_sgn[0]) = col.to_raw();
        (buf_sum_mag[0], buf_sum_sgn[0]) = col_sum.to_raw();

        if parity == 1 {
            subset_size += 1;
            (fns.add_fn)(
                &buf_sum_mag,
                &buf_sum_sgn,
                &buf_col_mag,
                &buf_col_sgn,
                &mut out_mag,
                &mut out_sgn,
            );
        } else {
            subset_size -= 1;
            (fns.sub_fn)(
                &buf_sum_mag,
                &buf_sum_sgn,
                &buf_col_mag,
                &buf_col_sgn,
                &mut out_mag,
                &mut out_sgn,
            );
        }

        col_sum = Bipedal3::from_raw(out_mag[0], out_sgn[0]);

        let term = col_sum.fold_mul_first_n(n);

        if subset_size % 2 == 1 {
            total = total - term;
        } else {
            total += term;
        }
    }

    if n % 2 == 1 {
        -total
    } else {
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed::Bipedal3Matrix;
    use crate::permanent::reference::permanent_mod3_reference;
    use crate::permanent::ryser::permanent_ryser;
    use crate::test_support::random_matrix;
    use gf2_core::gfp::Fp;
    use gf2_core::kernels::backend::contract::{assert_each, Implementation};

    fn to_bipedal3_matrix(row_major: &[Fp<3>], n: usize) -> Bipedal3Matrix {
        Bipedal3Matrix::from_row_major(n, n, row_major)
    }

    type BatchBackend = fn(&[Bipedal3Matrix]) -> Vec<Fp<3>>;

    fn scalar_batch_backend(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
        matrices.iter().map(permanent_bipedal3).collect()
    }

    fn avx2_detection_probes_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let previous = AVX2_DETECTION_PROBES.with(|probes| probes.replace(0));
        let result = f();
        let observed = AVX2_DETECTION_PROBES.with(|probes| probes.replace(previous));
        (result, observed)
    }

    #[test]
    fn packed_columns_keep_row_order_and_zero_padding() {
        // A permanent is invariant under transpose, so it cannot check layout.
        let mat = Bipedal3Matrix::from_row_major(2, 2, &[0, 1, 2, 0].map(Fp::new));
        let columns = pack_singleword_columns(2, |j| mat.col(j));
        let words: Vec<_> = columns.iter().map(|col| col.to_raw()).collect();
        assert_eq!(words, [(0b10, 0b10), (0b01, 0)]);
    }

    /// A single-matrix permanent does not probe for AVX2. The thread-local
    /// probe trace is host-independent and cannot race with sibling tests.
    #[test]
    fn test_single_matrix_permanent_does_not_probe_avx2() {
        let entries = vec![Fp::<3>::new(1); 4];
        let matrix = Bipedal3Matrix::from_row_major(2, 2, &entries);
        let (actual, avx2_probes) = avx2_detection_probes_during(|| permanent_bipedal3(&matrix));

        assert_eq!(actual, Fp::<3>::new(2));
        assert_eq!(avx2_probes, 0);
    }

    #[cfg(feature = "simd")]
    fn required_bipedal_avx2() -> gf2_kernels_simd::bipedal::BipedalAvx2Fns {
        gf2_kernels_simd::contract::require_detected("avx2", maybe_bipedal_avx2())
    }

    #[cfg(feature = "simd")]
    fn singleword_simd_batch_backend(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
        let fns = required_bipedal_avx2();
        matrices
            .iter()
            .map(|matrix| permanent_bipedal3_singleword_simd(matrix, &fns))
            .collect()
    }

    fn reference_batch_backend(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
        matrices
            .iter()
            .map(|matrix| {
                let n = matrix.cols();
                let row_major: Vec<_> = (0..n)
                    .flat_map(|i| (0..n).map(move |j| matrix.get(i, j)))
                    .collect();
                permanent_mod3_reference(&row_major, n)
            })
            .collect()
    }

    fn ryser_batch_backend(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
        matrices
            .iter()
            .map(|matrix| {
                let n = matrix.cols();
                let row_major: Vec<_> = (0..n)
                    .flat_map(|i| (0..n).map(move |j| matrix.get(i, j)))
                    .collect();
                permanent_ryser::<Fp<3>>(&row_major, n)
            })
            .collect()
    }

    #[cfg(feature = "parallel")]
    fn parallel_batch_backend(matrices: &[Bipedal3Matrix]) -> Vec<Fp<3>> {
        matrices
            .iter()
            .map(crate::permanent::parallel_bipedal3::permanent_bipedal3_parallel)
            .collect()
    }

    fn shared_permanent_behavioral_suite(name: &str, backend: BatchBackend) {
        let empty = vec![
            Bipedal3Matrix::from_row_major(0, 0, &[]),
            Bipedal3Matrix::from_row_major(0, 0, &[]),
        ];
        assert_eq!(backend(&empty), vec![Fp::<3>::new(1); 2], "{name}: 0x0");

        let one_by_one: Vec<_> = [0, 1, 2, 2]
            .into_iter()
            .map(|value| Bipedal3Matrix::from_row_major(1, 1, &[Fp::<3>::new(value)]))
            .collect();
        assert_eq!(
            backend(&one_by_one),
            vec![
                Fp::<3>::new(0),
                Fp::<3>::new(1),
                Fp::<3>::new(2),
                Fp::<3>::new(2),
            ],
            "{name}: 1x1 values"
        );

        let cases = [
            ([1, 0, 0, 1], 1),
            ([1, 1, 1, 1], 2),
            ([0, 2, 1, 0], 2),
            ([1, 2, 0, 0], 0),
        ];
        let matrices: Vec<_> = cases
            .iter()
            .map(|(entries, _)| {
                let entries: Vec<_> = entries.iter().copied().map(Fp::<3>::new).collect();
                Bipedal3Matrix::from_row_major(2, 2, &entries)
            })
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(_, value)| Fp::<3>::new(*value))
            .collect();
        assert_eq!(backend(&matrices), expected, "{name}: 2x2 contract");
    }

    /// Every F_3 permanent backend runs the same observable
    /// empty/identity/all-ones/zero-row contract.
    #[test]
    fn test_shared_permanent_backend_behavioral_suite() {
        let backends: Vec<(&str, BatchBackend)> = vec![
            ("generic Ryser", ryser_batch_backend),
            ("paper reference", reference_batch_backend),
            ("scalar bipedal", scalar_batch_backend),
            ("four-lane batch", permanent_bipedal3_batch),
            #[cfg(feature = "parallel")]
            ("parallel bipedal", parallel_batch_backend),
            #[cfg(feature = "simd")]
            ("singleword SIMD", singleword_simd_batch_backend),
        ];

        for (name, backend) in backends {
            shared_permanent_behavioral_suite(name, backend);
        }
    }

    /// Randomised conformance covers every dimension representable by one
    /// bipedal word. Dense inputs exercise the full Gray walk through n=17;
    /// larger dimensions carry a random zero row, which both kernels
    /// short-circuit to zero without the `2^n` walk.
    #[test]
    fn test_batched_randomized_conformance_all_singleword_sizes() {
        for n in 0..=63 {
            let matrices: Vec<_> = (0..4u64)
                .map(|lane| {
                    let seed = 0x83ee_dd07_0000_0000u64
                        .wrapping_add((n as u64) << 8)
                        .wrapping_add(lane);
                    let mut row_major = random_matrix::<3>(n, seed);
                    if n > 17 {
                        let zero_row = (seed as usize) % n;
                        row_major[zero_row * n..(zero_row + 1) * n].fill(Fp::<3>::new(0));
                    }
                    to_bipedal3_matrix(&row_major, n)
                })
                .collect();
            let expected = scalar_batch_backend(&matrices);
            let actual = permanent_bipedal3_batch(&matrices);
            assert_eq!(actual, expected, "batch/scalar mismatch at n={n}");
        }
    }

    /// Widths one through three must preserve the results and order of the
    /// matrices present rather than exposing results from padded SIMD lanes.
    #[test]
    fn test_batched_partial_widths_1_through_3() {
        let n = 7;
        let matrices: Vec<_> = (0..4u64)
            .map(|lane| {
                let row_major = random_matrix::<3>(n, 0x83ee_dd07_7000 + lane);
                to_bipedal3_matrix(&row_major, n)
            })
            .collect();
        for width in 1..=3 {
            assert_eq!(
                permanent_bipedal3_batch(&matrices[..width]),
                scalar_batch_backend(&matrices[..width]),
                "partial batch mismatch at width={width}"
            );
        }
    }

    /// Explicitly removing the detected kernel exercises the same route used
    /// on non-AVX2 and non-x86_64 hosts.
    #[test]
    fn test_batched_forced_non_avx2_fallback_matches_scalar() {
        let n = 8;
        let matrices: Vec<_> = (0..4u64)
            .map(|lane| {
                let row_major = random_matrix::<3>(n, 0x83ee_dd07_fa11 + lane);
                to_bipedal3_matrix(&row_major, n)
            })
            .collect();
        assert_eq!(
            permanent_bipedal3_batch_with_kernel(&matrices, None),
            scalar_batch_backend(&matrices)
        );
    }

    fn parse_f3_cas_vectors() -> Vec<(usize, Vec<Fp<3>>, Fp<3>)> {
        include_str!("../../tests/data/cas_permanent_f3_batch.csv")
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with("q,") {
                    return None;
                }
                let fields: Vec<_> = line.splitn(4, ',').collect();
                assert_eq!(fields.len(), 4, "malformed CAS row: {line}");
                assert_eq!(fields[0], "3", "CAS vector must be over F_3");
                let n = fields[1].parse::<usize>().expect("valid CAS dimension");
                let entries: Vec<_> = fields[2]
                    .split_whitespace()
                    .filter(|token| *token != "/")
                    .map(|token| {
                        Fp::<3>::new(token.parse::<u64>().expect("valid F_3 matrix entry"))
                    })
                    .collect();
                assert_eq!(entries.len(), n * n, "wrong CAS matrix shape at n={n}");
                let expected =
                    Fp::<3>::new(fields[3].parse::<u64>().expect("valid CAS permanent value"));
                Some((n, entries, expected))
            })
            .collect()
    }

    /// Four-lane batches agree with the committed `@/citation/SageMath2026` vectors.
    #[test]
    fn test_batched_matches_committed_cas_reference_vectors() {
        let vectors = parse_f3_cas_vectors();
        assert!(!vectors.is_empty());
        assert_eq!(vectors.len() % 4, 0, "CAS vectors must form full batches");
        for chunk in vectors.as_chunks::<4>().0 {
            let n = chunk[0].0;
            assert!(chunk.iter().all(|(chunk_n, _, _)| *chunk_n == n));
            let matrices: Vec<_> = chunk
                .iter()
                .map(|(_, entries, _)| to_bipedal3_matrix(entries, n))
                .collect();
            let expected: Vec<_> = chunk.iter().map(|(_, _, value)| *value).collect();
            assert_eq!(
                permanent_bipedal3_batch(&matrices),
                expected,
                "CAS batch mismatch at n={n}"
            );
        }
    }

    type Kernel = Box<dyn Fn(&Bipedal3Matrix) -> Fp<3>>;

    /// The single-matrix kernels of this build: the portable one on every
    /// host, and the AVX2 one when the `simd` feature is on and detected.
    fn singleword_kernels() -> Vec<Implementation<Kernel>> {
        let scalar: Kernel = Box::new(permanent_bipedal3);
        #[allow(unused_mut)]
        let mut kernels = vec![Implementation::new("bipedal3 singleword scalar", scalar)];
        #[cfg(feature = "simd")]
        {
            let fns = required_bipedal_avx2();
            let simd: Kernel = Box::new(move |mat| permanent_bipedal3_singleword_simd(mat, &fns));
            kernels.push(Implementation::new("bipedal3 singleword avx2", simd));
        }
        kernels
    }

    /// Every single-matrix kernel of this build agrees with the reference
    /// definition. The kernels run one loop for every order; order 17 is
    /// the lowest whose lane product needs the 16-lane fold step.
    #[test]
    fn test_singleword_kernels_match_reference() {
        assert_each(&singleword_kernels(), |kernel| {
            for n in [1, 2, 7, 8, 17] {
                for trial in 0..5 {
                    let entries = random_matrix::<3>(n, 0x686e_e1b5 + trial * 1_000_003);
                    assert_eq!(
                        kernel(&to_bipedal3_matrix(&entries, n)),
                        permanent_mod3_reference(&entries, n),
                        "n={n}, trial={trial}"
                    );
                }
            }
        });
    }

    #[test]
    fn test_permanent_empty_matrix() {
        let m = Bipedal3Matrix::from_row_major(0, 0, &[]);
        assert_eq!(
            permanent_bipedal3(&m),
            Fp::<3>::new(1),
            "0×0 permanent must be 1"
        );
    }

    #[test]
    fn test_permanent_1x1() {
        for v in 0u64..3 {
            let row = vec![Fp::<3>::new(v)];
            let m = Bipedal3Matrix::from_row_major(1, 1, &row);
            assert_eq!(
                permanent_bipedal3(&m),
                Fp::<3>::new(v),
                "1×1 permanent of [{v}] must be {v}"
            );
        }
    }

    #[test]
    fn test_permanent_identity_n() {
        for n in 1..=4usize {
            let mut id = vec![Fp::<3>::new(0); n * n];
            for i in 0..n {
                id[i * n + i] = Fp::<3>::new(1);
            }
            let m = Bipedal3Matrix::from_row_major(n, n, &id);
            assert_eq!(
                permanent_bipedal3(&m),
                Fp::<3>::new(1),
                "identity permanent must be 1 for n={n}"
            );
        }
    }

    #[test]
    fn test_permanent_all_ones_n() {
        // n! mod 3: {1, 2, 0, 0}
        let expected = [1u64, 2, 0, 0];
        for n in 1..=4usize {
            let ones = vec![Fp::<3>::new(1); n * n];
            let m = Bipedal3Matrix::from_row_major(n, n, &ones);
            assert_eq!(
                permanent_bipedal3(&m),
                Fp::<3>::new(expected[n - 1]),
                "all-ones permanent for n={n} must be {} (= n! mod 3)",
                expected[n - 1]
            );
        }
    }

    #[test]
    #[should_panic(expected = "matrix must be square")]
    fn test_permanent_bipedal3_panics_on_non_square() {
        let data = vec![Fp::<3>::new(0); 3 * 5];
        let m = Bipedal3Matrix::from_row_major(3, 5, &data);
        let _ = permanent_bipedal3(&m);
    }

    #[cfg(feature = "simd")]
    #[test]
    #[should_panic(expected = "permanent_bipedal3_singleword_simd: matrix must be square")]
    fn test_permanent_bipedal3_singleword_simd_panics_on_non_square() {
        let m = Bipedal3Matrix::from_row_major(3, 5, &[Fp::<3>::new(0); 3 * 5]);
        let _ = permanent_bipedal3_singleword_simd(&m, &required_bipedal_avx2());
    }

    fn square_zero_matrix(n: usize) -> Bipedal3Matrix {
        Bipedal3Matrix::from_row_major(n, n, &vec![Fp::<3>::new(0); n * n])
    }

    #[test]
    #[should_panic(expected = "matrices must not be empty")]
    fn test_batched_panics_on_empty_batch() {
        let _ = permanent_bipedal3_batch(&[]);
    }

    #[test]
    #[should_panic(expected = "at most four matrices are supported")]
    fn test_batched_panics_on_five_matrices() {
        let matrices: Vec<_> = (0..5).map(|_| square_zero_matrix(2)).collect();
        let _ = permanent_bipedal3_batch(&matrices);
    }

    #[test]
    #[should_panic(expected = "matrix[1] must be square")]
    fn test_batched_panics_on_non_square() {
        let data = vec![Fp::<3>::new(0); 3 * 5];
        let matrices = [
            square_zero_matrix(5),
            Bipedal3Matrix::from_row_major(3, 5, &data),
        ];
        let _ = permanent_bipedal3_batch(&matrices);
    }

    #[test]
    #[should_panic(expected = "matrix[1] has dimension 3, expected 2")]
    fn test_batched_panics_on_mixed_dimensions() {
        let matrices = [square_zero_matrix(2), square_zero_matrix(3)];
        let _ = permanent_bipedal3_batch(&matrices);
    }

    /// Every order admitted is walked in full, so all entries refuse 64
    /// before any work; the GPU entry refuses before it opens a device.
    #[test]
    fn test_every_entry_refuses_order_64() {
        fn refusal<T>(entry: impl FnOnce() -> T) -> String {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(entry)) {
                Ok(_) => panic!("order 64 was admitted"),
                Err(payload) => *payload.downcast().expect("a formatted message"),
            }
        }
        let matrices = [square_zero_matrix(64)];
        assert_eq!(
            refusal(|| permanent_bipedal3(&matrices[0])),
            "permanent_bipedal3: order must satisfy n <= 63; got n = 64"
        );
        assert_eq!(
            refusal(|| permanent_bipedal3_batch(&matrices)),
            "permanent_bipedal3_batch: order must satisfy n <= 63; got n = 64"
        );
        #[cfg(feature = "parallel")]
        assert_eq!(
            refusal(|| crate::permanent::permanent_bipedal3_parallel(&matrices[0])),
            "permanent_bipedal3_parallel_with_chunk: order must satisfy n <= 63; got n = 64"
        );
        #[cfg(feature = "simd")]
        assert_eq!(
            refusal(|| permanent_bipedal3_singleword_simd(&matrices[0], &required_bipedal_avx2())),
            "permanent_bipedal3_singleword_simd: order must satisfy n <= 63; got n = 64"
        );
        #[cfg(feature = "hip")]
        assert_eq!(
            refusal(|| crate::gpu::permanent_bipedal3_batch(&matrices)),
            "GPU permanent order must be in 1..=63, got 64"
        );
    }

    /// A zero row ends the call before the walk.
    #[cfg(feature = "simd")]
    #[test]
    fn test_permanent_bipedal3_singleword_simd_admits_order_63() {
        assert_eq!(
            permanent_bipedal3_singleword_simd(&square_zero_matrix(63), &required_bipedal_avx2()),
            Fp::<3>::new(0)
        );
    }
}

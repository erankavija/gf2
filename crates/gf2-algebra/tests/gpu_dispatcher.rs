//! Batch GPU dispatcher tests for `gf2_algebra::gpu`: every result of a
//! `permanent_{bipedal3,packed5,packed7}_batch` launch is compared with a CPU permanent of a
//! seeded random matrix.

#![cfg(feature = "hip")]

use gf2_algebra::gpu::HipError;
use gf2_algebra::packed::Bipedal3Matrix;
use gf2_algebra::permanent::ryser::permanent_ryser;
use gf2_algebra::test_support::random_matrix;
use gf2_core::gfp::Fp;

/// One lane past the 16-lane `Packed7` word, and odd, so the kernels apply the
/// outer Ryser sign. The kernels run one Gray-code loop for every order they
/// admit; a larger order repeats it.
const N: usize = 17;
/// Order of the leading diagonal block.
const K: usize = 8;
/// Matrices per launch, one device block each.
const M: usize = 1_000;

/// Compares a launch of `M` random matrices with their CPU permanents.
///
/// Each matrix is block-triangular before its rows and columns are rotated. The
/// rotations keep its permanent, the product of the permanents of the diagonal
/// blocks, which costs `2^K + 2^(N-K)` CPU steps instead of `2^N`. That product
/// ignores the off-diagonal block, so the rotations vary with the matrix and
/// bring every position into a diagonal block.
fn check_batch<const P: u64, T>(
    pack: fn(usize, usize, &[Fp<P>]) -> T,
    gpu: fn(&[T]) -> Result<Vec<Fp<P>>, HipError>,
) {
    let (inputs, expected): (Vec<T>, Vec<Fp<P>>) = (0..M as u64)
        .map(|trial| {
            let mut entries = random_matrix::<P>(N, 0xDEAD_BEEF + trial * 1_000_003);
            for row in K..N {
                entries[row * N..row * N + K].fill(Fp::new(0));
            }
            let block_permanent = |start: usize, end: usize| {
                let block: Vec<Fp<P>> = (start..end)
                    .flat_map(|row| entries[row * N + start..row * N + end].iter().copied())
                    .collect();
                permanent_ryser(&block, end - start)
            };
            let permanent = block_permanent(0, K) * block_permanent(K, N);
            let shift = trial as usize;
            let rotated: Vec<Fp<P>> = (0..N * N)
                .map(|cell| {
                    let (row, col) = ((cell / N + shift) % N, (cell % N + 3 * shift) % N);
                    entries[row * N + col]
                })
                .collect();
            (pack(N, N, &rotated), permanent)
        })
        .unzip();
    assert!(expected.iter().any(|value| value.value() != 0));

    let results = gpu(&inputs).expect("GPU permanent batch");
    assert_eq!(results.len(), M);
    for (index, (result, expected)) in results.iter().zip(&expected).enumerate() {
        assert_eq!(result, expected, "matrix {index} of order {N} over F_{P}");
    }
}

#[test]
fn test_permanent_bipedal3_batch_matches_cpu() {
    check_batch(
        Bipedal3Matrix::from_row_major,
        gf2_algebra::gpu::permanent_bipedal3_batch,
    );
}

#[cfg(feature = "f5")]
#[test]
fn test_permanent_packed5_batch_matches_cpu() {
    check_batch(
        gf2_algebra::packed::Packed5Matrix::from_row_major,
        gf2_algebra::gpu::permanent_packed5_batch,
    );
}

#[cfg(feature = "f7")]
#[test]
fn test_permanent_packed7_batch_matches_cpu() {
    check_batch(
        gf2_algebra::packed::Packed7Matrix::from_row_major,
        gf2_algebra::gpu::permanent_packed7_batch,
    );
}

/// `gpu_hidden_device.rs` covers the `false` result.
#[test]
fn test_has_usable_device_reports_true_on_a_device_host() {
    assert!(gf2_algebra::gpu::has_usable_device());
}

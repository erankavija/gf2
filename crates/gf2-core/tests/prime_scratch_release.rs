//! Specialised-prime products free their scratch by the time the call
//! returns: a larger call after a smaller one leaves no allocation behind and
//! grows nothing in place.
#![cfg(all(feature = "simd", feature = "test-support"))]

use gf2_core::bench_seed::fp_vec_from_seed;
use gf2_core::field::FiniteField;
use gf2_core::gfp::Fp;
use thread_allocations::{count, CountingAllocator, Counts};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn values<const P: u64>(n: usize, seed: u64) -> Vec<Fp<P>> {
    fp_vec_from_seed::<P>(n, seed).as_slice().to_vec()
}

fn assert_released(label: &str, counts: Counts) {
    assert_eq!(counts.reallocations, 0, "{label}: {counts:?}");
    assert_eq!(
        counts.allocations, counts.deallocations,
        "{label}: {counts:?}"
    );
}

/// Runs the whole product at `small`, then counts it at `large`.
fn gemm<const P: u64>(label: &str, small: (usize, usize, usize), large: (usize, usize, usize)) {
    let product = |(m, k, n): (usize, usize, usize)| {
        let a = values::<P>(m * k, 1);
        let b_t = values::<P>(n * k, 2);
        let mut out = vec![Fp::<P>::new(0); m * n];
        count(|| {
            Fp::<P>::try_simd_gemm_classical(
                gf2_core::reference::Routes::AUTOMATIC,
                &a,
                &b_t,
                m,
                k,
                n,
                &mut out,
                None,
            )
        })
        .1
    };
    product(small);
    assert_released(label, product(large));
}

#[test]
fn montgomery_integer_block_releases_its_panel() {
    gemm::<1_000_000_007>("integer block", (4, 16, 4), (8, 256, 8));
}

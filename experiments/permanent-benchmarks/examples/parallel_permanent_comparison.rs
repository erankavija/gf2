//! Serial and Rayon bipedal permanent comparison for `@/issue/2c109c8d`.

use std::hint::black_box;
use std::time::Instant;

use gf2_algebra::packed::{Bipedal3Matrix, Packed5Matrix, Packed7Matrix};
use gf2_algebra::permanent::parallel_bipedal3::{
    permanent_bipedal3_parallel_with_chunk, permanent_chunk_len,
};
use gf2_algebra::permanent::{
    permanent_bipedal3, permanent_bipedal5, permanent_bipedal5_parallel_with_chunk,
    permanent_bipedal7, permanent_bipedal7_parallel_with_chunk,
};
use gf2_algebra::test_support::{host_fingerprint, random_matrix};
use gf2_core::gfp::Fp;
use rayon::{ThreadPool, ThreadPoolBuilder};

const ORDERS: [usize; 3] = [12, 14, 16];
// The conservative chunk length makes one block throughout the F7 domain.
// Use the same explicit chunk for all three fields to exercise the shared
// schedule from four blocks at n=12 to 64 blocks at n=16.
const COMPARISON_CHUNK: usize = 1024;
const SAMPLES: usize = 7;

fn median_ns<const P: u64>(expected: Fp<P>, run: impl Fn() -> Fp<P>) -> u128 {
    assert_eq!(black_box(run()), expected);
    let mut samples = [0; SAMPLES];
    for sample in &mut samples {
        let start = Instant::now();
        let result = black_box(run());
        *sample = start.elapsed().as_nanos();
        assert_eq!(result, expected);
    }
    samples.sort_unstable();
    samples[SAMPLES / 2]
}

fn compare<const P: u64, M: Sync>(
    host: &str,
    pools: &[ThreadPool],
    from_row_major: fn(&[Fp<P>], usize, usize) -> M,
    serial: fn(&M) -> Fp<P>,
    parallel: fn(&M, usize) -> Fp<P>,
) {
    for n in ORDERS {
        let seed = 0x2c10_9c8d + n as u64;
        let matrix = from_row_major(&random_matrix(n, seed), n, n);
        let expected = serial(&matrix);
        let serial_time = median_ns(expected, || serial(black_box(&matrix)));
        println!("{host},F_{P},{n},serial,1,NA,{seed:#x},{SAMPLES},{serial_time}");
        for pool in pools {
            let parallel_time = median_ns(expected, || {
                pool.install(|| parallel(black_box(&matrix), COMPARISON_CHUNK))
            });
            let workers = pool.current_num_threads();
            println!(
                "{host},F_{P},{n},parallel,{workers},{COMPARISON_CHUNK},{seed:#x},{SAMPLES},{parallel_time}"
            );
        }
    }
}

fn main() {
    let host = std::env::args().nth(1).expect("pass the host name");
    let pools = [1, 12].map(|workers| {
        ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
    });
    println!("# host configuration = {}", host_fingerprint());
    println!(
        "# parallel rows use explicit chunk_subsets={COMPARISON_CHUNK}, configured default chunk_subsets={}",
        permanent_chunk_len()
    );
    println!("host,field,n,route,workers,chunk_subsets,seed,samples,median_ns");
    compare(
        &host,
        &pools,
        Bipedal3Matrix::from_row_major,
        permanent_bipedal3,
        permanent_bipedal3_parallel_with_chunk,
    );
    compare(
        &host,
        &pools,
        Packed5Matrix::from_row_major,
        permanent_bipedal5,
        permanent_bipedal5_parallel_with_chunk,
    );
    compare(
        &host,
        &pools,
        Packed7Matrix::from_row_major,
        permanent_bipedal7,
        permanent_bipedal7_parallel_with_chunk,
    );
}

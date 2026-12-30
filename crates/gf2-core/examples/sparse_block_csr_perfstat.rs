//! Fixed-iteration sparse matvec harness for `perf stat`: each mode runs
//! exactly the requested number of LDPC-sized matvecs, where Criterion would
//! adapt the iteration count. `block_csr_prefetch` mode requires a distance and
//! a matrix that issue at least one prefetch hint.

use gf2_core::reference::{BlockCsrPrefetch, Routes};
use gf2_core::sparse::{deterministic_sparse_bitvec_fixture, deterministic_sparse_fixture};
use std::env;
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::time::Instant;

fn parse_arg(args: &[String], name: &str) -> Option<usize> {
    args.windows(2).find_map(|window| {
        (window[0] == name)
            .then(|| window[1].parse().ok())
            .flatten()
    })
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mode = args
        .windows(2)
        .find_map(|window| (window[0] == "--mode").then(|| window[1].as_str()))
        .unwrap_or("csr");
    let rows = parse_arg(&args, "--rows").unwrap_or(8192);
    let cols = parse_arg(&args, "--cols").unwrap_or(16384);
    let row_weight = parse_arg(&args, "--row-weight").unwrap_or(32);
    let prefetch_distance = parse_arg(&args, "--prefetch-distance").unwrap_or(16);
    let iters = parse_arg(&args, "--iters").unwrap_or(100_000);

    let csr = deterministic_sparse_fixture(rows, cols, row_weight);
    let block = match parse_arg(&args, "--block-rows") {
        Some(rows) => csr.to_block_csr(rows),
        None => csr.to_default_block_csr(),
    };
    let block_rows = block.block_rows();
    let x = deterministic_sparse_bitvec_fixture(cols);
    let distance = if mode == "block_csr_prefetch" {
        prefetch_distance
    } else {
        0
    };
    // One hint per entry with another `distance` places later in its row.
    let hints: usize = if cfg!(target_arch = "x86_64") && distance > 0 {
        (0..rows)
            .map(|r| csr.row_iter(r).count().saturating_sub(distance))
            .sum()
    } else {
        0
    };
    assert!(
        mode != "block_csr_prefetch" || hints > 0,
        "distance {prefetch_distance} issues no prefetch hint on this matrix and target"
    );
    let routes = Routes::AUTOMATIC.with_block_csr_prefetch(
        NonZeroUsize::new(distance)
            .map_or(BlockCsrPrefetch::Automatic, BlockCsrPrefetch::Lookahead),
    );
    assert_eq!(
        routes.on(&block).matvec(&x),
        csr.matvec(&x),
        "block-CSR harness must match CSR before timing"
    );

    let start = Instant::now();
    let mut checksum = 0u64;
    for _ in 0..iters {
        let y = match mode {
            "csr" => csr.matvec(black_box(&x)),
            "block_csr_no_prefetch" => block.matvec(black_box(&x)),
            "block_csr_prefetch" => routes.on(&block).matvec(black_box(&x)),
            other => panic!(
                "unknown --mode {other}; expected csr, block_csr_no_prefetch, or block_csr_prefetch"
            ),
        };
        checksum ^= y
            .words()
            .iter()
            .fold(y.len() as u64, |acc, &word| acc.rotate_left(1) ^ word);
    }

    let elapsed = start.elapsed();
    println!(
        "mode={mode} rows={rows} cols={cols} row_weight={row_weight} block_rows={block_rows} \
         prefetch_distance={distance} hints_per_product={hints} iters={iters} elapsed={elapsed:?} checksum={checksum}"
    );
}

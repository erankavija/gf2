//! Release-only adapter for the square scaling curves of @/issue/5efce4b2.

use gf2_core::bench_seed::splitmix64;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gf2m::{Gf256, Poly11d};
use gfpn_compare::{find_cell, run_cell, write_fixture, CallingThread, Result};
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

fn binary_matrix(n: usize, mut seed: u64) -> FieldMatrix<Gf256<Poly11d>> {
    let mut a = FieldMatrix::new(n, n, Gf256::zero());
    for r in 0..n {
        for c in 0..n {
            a.set(r, c, Gf256::new(splitmix64(&mut seed) as u8));
        }
    }
    a
}

fn elapsed<T>(call: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let result = black_box(call());
    (result, start.elapsed())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cell @ .., thread] if cell.len() == 6 && thread == "pool-worker" => {
            // The default size honors RAYON_NUM_THREADS, as the global pool's does.
            rayon::ThreadPoolBuilder::new()
                .build()?
                .install(|| measure(cell))
        }
        cell => measure(cell),
    }
}

fn measure(args: &[String]) -> Result<()> {
    let [mode, field, op, order, fixture, out] = args else {
        return Err("expected fixture|run FIELD gemm|ple|inv N FIXTURE OUT [pool-worker]".into());
    };
    let n: usize = order.parse()?;
    if field == "2^8" && mode == "run" {
        // Match the native M4RIE driver's low-byte SplitMix64 input stream.
        let a = binary_matrix(n, 0xc0ffee);
        let workers = rayon::current_num_threads();
        let time = match op.as_str() {
            "gemm" => {
                let b = binary_matrix(n, 0xc0ffef);
                elapsed(|| gemm(&a, &b)).1
            }
            "ple" => {
                let (factors, time) = elapsed(|| a.ple());
                assert_eq!(factors.rank(), n, "singular binary fixture");
                time
            }
            "inv" => {
                let (inv, time) = elapsed(|| a.inv());
                inv.ok_or("singular binary fixture")?;
                time
            }
            _ => return Err("unknown binary operation".into()),
        };
        println!(
            "{}",
            serde_json::json!({
                "ns_per_call": time.as_nanos(),
                "workers": workers,
                "calling_thread": CallingThread::current(),
            })
        );
        return Ok(());
    }

    let source = match op.as_str() {
        "gemm" => "gemm/n1024",
        "ple" => "ple/n256-full-rank",
        "inv" => "inv/n256-full-rank",
        _ => return Err("unknown extension operation".into()),
    };
    let mut cell = find_cell(&format!("{field}/{source}")).ok_or("unknown field")?;
    cell.rows = n;
    cell.cols = n;
    match mode.as_str() {
        "fixture" => {
            write_fixture(cell, Path::new(fixture))?;
        }
        "run" => {
            let time = run_cell(
                cell,
                Path::new(fixture),
                Path::new(out),
                None,
                Duration::ZERO,
            )?;
            println!("{}", serde_json::to_string(&time)?);
        }
        _ => return Err("unknown mode".into()),
    }
    Ok(())
}

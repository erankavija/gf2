//! Release-only adapter for the square scaling curves of @/issue/5efce4b2.

use gf2_core::bench_seed::splitmix64;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::Permutation;
use gf2_core::gf2m::{Gf256, Poly11d};
use gfpn_compare::{
    check_output, find_cell, run_cell, run_cell_steady, sample, write_fixture, CallingThread,
    Result,
};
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

#[derive(PartialEq)]
enum Binary {
    Matrix(FieldMatrix<Gf256<Poly11d>>),
    Factors(
        Permutation,
        FieldMatrix<Gf256<Poly11d>>,
        FieldMatrix<Gf256<Poly11d>>,
    ),
}

impl Binary {
    /// What `m4rie_bench` prints for the same output: the rank of a
    /// factorization, else FNV-1a over the elements in row-major order.
    fn check(&self) -> u64 {
        match self {
            Self::Factors(_, l, _) => l.cols() as u64,
            Self::Matrix(m) => (0..m.rows())
                .flat_map(|r| (0..m.cols()).map(move |c| m.get(r, c).value()))
                .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
                }),
        }
    }
}

/// The GF(2^8) arm writes no output file: a steady sample compares its first and
/// last outputs here.
fn measure_binary(op: &str, n: usize, floor: Option<Duration>) -> Result<()> {
    // Match the native M4RIE driver's low-byte SplitMix64 input stream.
    let a = binary_matrix(n, 0xc0ffee);
    let b = (op == "gemm").then(|| binary_matrix(n, 0xc0ffef));
    let call = || -> Result<(Binary, Duration)> {
        Ok(match op {
            "gemm" => {
                let b = b.as_ref().expect("gemm operand");
                let (product, time) = elapsed(|| gemm(&a, b));
                (Binary::Matrix(product), time)
            }
            "ple" => {
                let a = a.clone();
                let (factors, time) = elapsed(|| a.ple());
                assert_eq!(factors.rank(), n, "singular binary fixture");
                let (p, l, e) = factors.into_factors();
                (Binary::Factors(p, l, e), time)
            }
            "inv" => {
                let (inv, time) = elapsed(|| a.inv());
                (Binary::Matrix(inv.ok_or("singular binary fixture")?), time)
            }
            _ => return Err("unknown binary operation".into()),
        })
    };
    let workers = rayon::current_num_threads();
    let calling_thread = CallingThread::current();
    let reply = match floor {
        None => serde_json::json!({
            "ns_per_call": call()?.1.as_nanos(),
            "workers": workers,
            "calling_thread": calling_thread,
        }),
        Some(floor) => {
            if floor.is_zero() {
                return Err("the steady-state floor must be positive".into());
            }
            let mut first = None;
            let (sample, last) = sample(true, floor, call, |output| {
                first = Some(output);
                Ok(())
            })?;
            if first != last {
                return Err("the last output differs from the first".into());
            }
            let first = first.expect("warm-up output");
            if let Binary::Factors(p, l, e) = &first {
                if p.apply(&gemm(l, e)) != a {
                    return Err("the factors do not reconstruct the input".into());
                }
            }
            let output_check = first.check();
            serde_json::json!({
                "output_check": output_check,
                "calls": sample.calls,
                "total_ns": sample.total.as_nanos(),
                "cold_ns": sample.cold.expect("warm-up").as_nanos(),
                "ns_per_call": sample.total.as_nanos() as f64 / sample.calls as f64,
                "workers": workers,
                "calling_thread": calling_thread,
            })
        }
    };
    println!("{reply}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cell @ .., thread] if thread == "pool-worker" => {
            // The default size honors RAYON_NUM_THREADS, as the global pool's does.
            rayon::ThreadPoolBuilder::new()
                .build()?
                .install(|| measure(cell))
        }
        cell => measure(cell),
    }
}

fn measure(args: &[String]) -> Result<()> {
    let (args, floor) = match args {
        [cell @ .., steady, ms] if steady == "steady" => {
            (cell, Some(Duration::from_millis(ms.parse()?)))
        }
        cell => (cell, None),
    };
    let [mode, field, op, order, fixture, out, expected @ ..] = args else {
        return Err(
            "expected fixture|run|check FIELD gemm|ple|inv N FIXTURE OUT [EXPECTED] \
             [steady FLOOR_MS] [pool-worker]"
                .into(),
        );
    };
    let n: usize = order.parse()?;
    if field == "2^8" && mode == "run" {
        return measure_binary(op, n, floor);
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
            let (fixture, out) = (Path::new(fixture), Path::new(out));
            let time = match floor {
                Some(floor) => run_cell_steady(cell, fixture, out, floor)?,
                None => run_cell(cell, fixture, out, None, Duration::ZERO)?,
            };
            println!("{}", serde_json::to_string(&time)?);
        }
        "check" => {
            let [expected] = expected else {
                return Err("check needs the expected directory".into());
            };
            let (fixture, out) = (Path::new(fixture), Path::new(out));
            check_output(cell, fixture, out, Path::new(expected))?;
        }
        _ => return Err("unknown mode".into()),
    }
    Ok(())
}

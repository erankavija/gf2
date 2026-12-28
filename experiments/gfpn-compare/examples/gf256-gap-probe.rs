//! Diagnostic probe of the GF(2^8) square product gap at orders 1024-4096,
//! @/issue/ddb90ffb.
//!
//! Run through `experiments/gfpn-compare/gf256-gap.sh`. The sliced arm
//! measures the library's bit-plane arithmetic with selectable binary leaves.
//! Under `PSLICED` the leaf times are summed across Rayon workers. Both
//! `sliced` and `auto` check against the blocked byte product independently
//! of the default square dispatch. Each mode reports the route, an equality
//! check and SHA-256 digests of the product and reference in row order.
//! Run with no arguments for the mode list.
use experiments_common::Sha256Digest;
use gf2_core::bench_seed::splitmix64;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gf2m::{gf256_karatsuba_for_test, Gf256, Gf2mField, Gf2mWideConfig, Poly11d};
use gf2_core::matrix::BitMatrix;
use gf2_core::reference::{Extent, M4rmShape, Routes, SkinnyOutput};
use gf2_kernels_simd::gf256_region::{detect, GemmBlock, SplitTable};
use std::hint::black_box;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

type F = Gf256<Poly11d>;

fn matrix(n: usize, mut seed: u64) -> FieldMatrix<F> {
    FieldMatrix::from_row_major(
        n,
        n,
        (0..n * n)
            .map(|_| F::new(splitmix64(&mut seed) as u8))
            .collect(),
    )
}

fn bytes(m: &FieldMatrix<F>) -> Vec<u8> {
    F::as_byte_slice(m.clone().into_row_major().as_slice()).to_vec()
}

fn byte_product(n: usize, a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut c = vec![0; n * n];
    Gf2mField::gf256().gf256_gemm(n, n, n, a, b, &mut c);
    c
}

fn mul8(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        b >>= 1;
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= Poly11d::MODULUS[0] as u8;
        }
    }
    r
}

struct Perf {
    ctl: Option<(std::fs::File, std::fs::File)>,
}
impl Perf {
    fn new() -> Self {
        let ctl = std::env::var("PERF_CTL").ok().map(|c| {
            let ack = std::env::var("PERF_ACK").unwrap();
            (
                std::fs::OpenOptions::new().write(true).open(c).unwrap(),
                std::fs::File::open(ack).unwrap(),
            )
        });
        Perf { ctl }
    }
    fn cmd(&mut self, s: &str) {
        if let Some((c, a)) = &mut self.ctl {
            c.write_all(s.as_bytes()).unwrap();
            let mut buf = [0u8; 5];
            let _ = a.read(&mut buf);
        }
    }
}

/// Times `reps` calls after one warmup and returns the last call's result.
fn measured<T>(mut op: impl FnMut() -> T, reps: usize) -> T {
    let mut last = black_box(op());
    let mut perf = Perf::new();
    let mut ms = Vec::new();
    for _ in 0..reps {
        perf.cmd("enable\n");
        let s = Instant::now();
        last = black_box(op());
        ms.push(s.elapsed().as_secs_f64() * 1e3);
        perf.cmd("disable\n");
    }
    let mut v = ms.clone();
    v.sort_by(f64::total_cmp);
    println!(
        "median_ms={:.3} min_ms={:.3} max_ms={:.3} samples_ms={:.3?}",
        v[v.len() / 2],
        v[0],
        v[v.len() - 1],
        ms
    );
    last
}

fn bit_bytes(m: &BitMatrix) -> Vec<u8> {
    (0..m.rows())
        .flat_map(|r| m.row_words(r).iter().flat_map(|w| w.to_le_bytes()))
        .collect()
}

/// Prints the equality check and the SHA-256 digests of the timed product
/// and of the library reference product.
fn report(reference: &str, product: &[u8], expected: &[u8]) {
    let verdict = if product == expected {
        "equal"
    } else {
        "differs"
    };
    println!("check={reference}-{verdict}");
    println!(
        "digest sha256={} {reference}_sha256={}",
        Sha256Digest::of(product),
        Sha256Digest::of(expected)
    );
}

fn tables() -> [SplitTable; 256] {
    std::array::from_fn(|c| SplitTable {
        low: std::array::from_fn(|x| mul8(c as u8, x as u8)),
        high: std::array::from_fn(|x| mul8(c as u8, (x as u8) << 4)),
    })
}

/// gemm_bytes with B copied once into an aligned buffer at stride n + pad.
fn blocked(n: usize, depth: usize, width: usize, pad: usize, column_outer: bool, reps: usize) {
    let a = matrix(n, 0xc0ffee);
    let b = matrix(n, 0xc0ffef);
    let want = bytes(&gemm(&a, &b));
    let (a, b) = (bytes(&a), bytes(&b));
    let f = detect().unwrap();
    let t = tables();
    let stride = n + pad;
    let run = || {
        let mut buf = vec![0u8; n * stride + 64];
        let off = buf.as_ptr().align_offset(64);
        let bb = &mut buf[off..off + n * stride];
        for r in 0..n {
            bb[r * stride..r * stride + n].copy_from_slice(&b[r * n..r * n + n]);
        }
        let bb = &*bb;
        let mut c = vec![0u8; n * n];
        let step = |p: usize, j: usize, c: &mut [u8]| {
            (f.gemm_block_fn)(
                &GemmBlock {
                    tables: &t,
                    a: &a[p..],
                    a_stride: n,
                    b: &bb[p * stride + j..],
                    b_stride: stride,
                    rows: n,
                    depth: depth.min(n - p),
                    width: width.min(n - j),
                },
                &mut c[j..],
                n,
            )
        };
        if std::env::var("PBLOCK").is_ok() {
            use rayon::prelude::*;
            let workers = rayon::current_num_threads();
            let rows = (n / workers).div_ceil(4).max(1) * 4;
            c.par_chunks_mut(rows * n).enumerate().for_each(|(i, cc)| {
                let r0 = i * rows;
                let m = cc.len() / n;
                for p in (0..n).step_by(depth) {
                    for j in (0..n).step_by(width) {
                        (f.gemm_block_fn)(
                            &GemmBlock {
                                tables: &t,
                                a: &a[r0 * n + p..],
                                a_stride: n,
                                b: &bb[p * stride + j..],
                                b_stride: stride,
                                rows: m,
                                depth: depth.min(n - p),
                                width: width.min(n - j),
                            },
                            &mut cc[j..],
                            n,
                        );
                    }
                }
            });
            return c;
        }
        if column_outer {
            for j in (0..n).step_by(width) {
                for p in (0..n).step_by(depth) {
                    step(p, j, &mut c);
                }
            }
        } else {
            for p in (0..n).step_by(depth) {
                for j in (0..n).step_by(width) {
                    step(p, j, &mut c);
                }
            }
        }
        c
    };
    assert!(run() == want, "blocked product differs");
    let c = measured(run, reps);
    let order = if column_outer {
        "width-outer"
    } else {
        "depth-outer"
    };
    let split = if std::env::var("PBLOCK").is_ok() {
        "rows-over-pool"
    } else {
        "serial"
    };
    println!(
        "route block depth={depth} width={width} b_stride={stride} order={order} split={split}"
    );
    report("gemm", &c, &want);
}

fn env_or(name: &str, d: usize) -> usize {
    std::env::var(name).ok().map_or(d, |v| v.parse().unwrap())
}

/// GF(2) product through column tiles of TILE_W words and slabs of TILE_D
/// eight-bit inner chunks, each chunk a 256-entry table of tile rows,
/// accumulated by the dispatched `xor_table_rows_accumulate_fn`.
fn tiled(a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    assert!(k % 8 == 0 && n % 64 == 0);
    let w = env_or("TILE_W", 8).min(n / 64);
    let depth = env_or("TILE_D", 8);
    let fns = gf2_kernels_simd::detect().unwrap();
    let chunks = k / 8;
    let mut c = BitMatrix::zeros(m, n);
    let mut acc = vec![0u64; m * w];
    let mut tables = vec![0u64; depth * 256 * w];
    let mut idx = vec![0u8; m * depth];
    for t0 in (0..n / 64).step_by(w) {
        acc.iter_mut().for_each(|x| *x = 0);
        for c0 in (0..chunks).step_by(depth) {
            let d = depth.min(chunks - c0);
            for p in 0..d {
                let tab = &mut tables[p * 256 * w..(p + 1) * 256 * w];
                for u in 1..256usize {
                    let low = u.trailing_zeros() as usize;
                    let prev = u & (u - 1);
                    let row = b.row_words(8 * (c0 + p) + low);
                    let (head, tail) = tab.split_at_mut(u * w);
                    let src = &head[prev * w..prev * w + w];
                    for i in 0..w {
                        tail[i] = src[i] ^ row[t0 + i];
                    }
                }
            }
            for r in 0..m {
                let bytes = a.row_words(r);
                for p in 0..d {
                    let ch = c0 + p;
                    idx[r * d + p] = (bytes[ch / 8] >> (8 * (ch % 8))) as u8;
                }
            }
            (fns.xor_table_rows_accumulate_fn)(
                &mut acc,
                w,
                &idx[..m * d],
                d,
                &tables[..d * 256 * w],
                256,
            );
        }
        for r in 0..m {
            c.row_words_mut(r)[t0..t0 + w].copy_from_slice(&acc[r * w..r * w + w]);
        }
    }
    c
}

/// Binary-product time summed over every thread that runs a leaf.
static MUL_NS: AtomicU64 = AtomicU64::new(0);

fn m4rm_routes(width: usize, count: usize) -> Routes {
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(Extent::Exactly(width.try_into().unwrap()))
        .with_table_count(Extent::Exactly(count.try_into().unwrap()));
    Routes::AUTOMATIC
        .with_m4rm(shape)
        .with_skinny_output(SkinnyOutput::Baseline)
}

fn sliced_product<const PARALLEL: bool>(
    a: &[u8],
    b: &[u8],
    n: usize,
    leaf: usize,
    phases: &mut [f64; 4],
) -> Vec<u8> {
    let binary = |a: &BitMatrix, b: &BitMatrix| {
        let s = Instant::now();
        let p = if leaf == 0 {
            // The library's leaf, serial inside its parallel product.
            gf2_core::alg::m4rm::multiply(a, b)
        } else if leaf == 1 {
            tiled(a, b)
        } else if leaf == 2 {
            gf2_core::reference::m4rm_multiply_serial(
                m4rm_routes(env_or("SCHED_WIDTH", 8), env_or("SCHED_COUNT", 8)),
                a,
                b,
            )
        } else {
            a.strassen_mul_for_test(b, leaf, 16)
        };
        MUL_NS.fetch_add(s.elapsed().as_nanos() as u64, Ordering::Relaxed);
        p
    };
    let mut start = Instant::now();
    let mut out = vec![0; n * n];
    let mut phases = phases.iter_mut();
    gf256_karatsuba_for_test::<PARALLEL>(
        a,
        b,
        n,
        Poly11d::MODULUS[0] as u8,
        &mut out,
        binary,
        || {
            *phases.next().unwrap() += start.elapsed().as_secs_f64() * 1e3;
            start = Instant::now();
        },
    );
    out
}

const USAGE: &str = "\
usage: gf256-gap-probe MODE N ARGS... (N the order, REPS the timed calls after one warmup)
  auto N REPS                    gf2 default `gemm` (Gf256<Poly11d>)
  block N DEPTH WIDTH PAD REPS   measurement arm: production AVX2 block kernel, B at stride N+PAD
  order N DEPTH WIDTH PAD REPS   measurement arm: as block, width-outer block order
  binary N REPS                  BitMatrix product (M4RM)
  sched N WIDTH COUNT REPS        M4RM with a forced table schedule
  tiled N REPS                   eight-bit-table GF(2) product (TILE_W, TILE_D)
  strassen N LEAF REPS           test-support Strassen over M4RM leaves
  sliced N LEAF REPS             measurement arm: bytes to 8 bit planes, 27 Karatsuba products, reduce, bytes
  win N THRESH REPS              field::winograd over Gf256
env: PBLOCK splits block rows over Rayon; PSLICED runs the 27 products as Rayon tasks;
     PERF_CTL / PERF_ACK name perf --control fifos, enabled around timed calls only";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let mode = args[0].as_str();
    let n: usize = args[1].parse().unwrap();
    let num = |i: usize| -> usize { args[i].parse().unwrap() };
    print!(
        "indication mode={mode} n={n} args={:?} workers={} ",
        &args[2..],
        rayon::current_num_threads()
    );
    match mode {
        "auto" => {
            let a = matrix(n, 0xc0ffee);
            let b = matrix(n, 0xc0ffef);
            let c = measured(|| gemm(&a, &b), num(2));
            let route = gf2_core::gf2m::take_last_gf256_gemm_route();
            let blocking = gf2_core::gf2m::Gf256GemmBlocking::structural();
            println!("route gemm last_route={route:?} blocking={blocking:?}");
            report(
                "byte-gemm",
                &bytes(&c),
                &byte_product(n, &bytes(&a), &bytes(&b)),
            );
        }
        "block" | "order" => blocked(n, num(2), num(3), num(4), mode == "order", num(5)),
        "binary" => {
            let a = BitMatrix::random_seeded(n, n, 1);
            let b = BitMatrix::random_seeded(n, n, 2);
            let c = measured(|| gf2_core::alg::m4rm::multiply(&a, &b), num(2));
            let route = gf2_core::alg::m4rm::m4rm_schedule_route(n, n);
            println!("route m4rm schedule={route:?}");
            report("bitmatrix-mul", &bit_bytes(&c), &bit_bytes(&(&a * &b)));
        }
        "sched" => {
            let a = BitMatrix::random_seeded(n, n, 1);
            let b = BitMatrix::random_seeded(n, n, 2);
            let routes = m4rm_routes(num(2), num(3));
            let forced = gf2_core::reference::m4rm_schedule(routes, n, n);
            let r = gf2_core::alg::m4rm::m4rm_schedule_route(n, n);
            print!("default_route={:?} ", r);
            let f = || gf2_core::reference::m4rm_multiply_serial(routes, &a, &b);
            assert!(f() == &a * &b);
            let c = measured(f, num(4));
            println!("route m4rm forced={forced:?} default={r:?}");
            report("bitmatrix-mul", &bit_bytes(&c), &bit_bytes(&(&a * &b)));
        }
        "tiled" => {
            let a = BitMatrix::random_seeded(n, n, 1);
            let b = BitMatrix::random_seeded(n, n, 2);
            assert!(tiled(&a, &b) == &a * &b);
            let c = measured(|| tiled(&a, &b), num(2));
            let w = env_or("TILE_W", 8).min(n / 64);
            println!(
                "route tiled tile_words={w} chunks_per_slab={}",
                env_or("TILE_D", 8)
            );
            report("bitmatrix-mul", &bit_bytes(&c), &bit_bytes(&(&a * &b)));
        }
        "strassen" => {
            let a = BitMatrix::random_seeded(n, n, 1);
            let b = BitMatrix::random_seeded(n, n, 2);
            let leaf = num(2);
            assert!(a.strassen_mul_for_test(&b, leaf, 16) == &a * &b);
            let c = measured(|| a.strassen_mul_for_test(&b, leaf, 16), num(3));
            println!("route strassen leaf={leaf} k=16");
            report("bitmatrix-mul", &bit_bytes(&c), &bit_bytes(&(&a * &b)));
        }
        "sliced" => {
            let a = bytes(&matrix(n, 0xc0ffee));
            let b = bytes(&matrix(n, 0xc0ffef));
            let leaf = num(2);
            let parallel = std::env::var("PSLICED").is_ok();
            let sliced = if parallel {
                sliced_product::<true>
            } else {
                sliced_product::<false>
            };
            let expected = byte_product(n, &a, &b);
            assert!(sliced(&a, &b, n, leaf, &mut [0.0; 4]) == expected);
            let reps = num(3);
            MUL_NS.store(0, Ordering::Relaxed);
            let mut ph2 = [0.0; 4];
            let c = measured(|| sliced(&a, &b, n, leaf, &mut ph2), reps);
            let k = (reps + 1) as f64;
            let mul = MUL_NS.load(Ordering::Relaxed) as f64 / 1e6 / k;
            let ph = ph2.map(|x| x / k);
            if parallel {
                // Leaves overlap in time, so their summed time is not a share of the wall time.
                println!(
                    "phases_ms split={:.3} karatsuba={:.3} (binary_products_thread_sum={:.3}) reduce={:.3} join={:.3}",
                    ph[0], ph[1], mul, ph[2], ph[3]
                );
            } else {
                println!(
                    "phases_ms split={:.3} karatsuba={:.3} (binary_products={:.3} xor={:.3}) reduce={:.3} join={:.3}",
                    ph[0], ph[1], mul, ph[1] - mul, ph[2], ph[3]
                );
            }
            let leaf_route = match leaf {
                0 => "bitmatrix-mul",
                1 => "tiled",
                2 => "forced-schedule",
                _ => "strassen",
            };
            let tasks = if parallel { "pool" } else { "serial" };
            println!(
                "route sliced planes=8 karatsuba_depth=3 leaves=27 leaf={leaf_route} tasks={tasks}"
            );
            report("byte-gemm", &c, &expected);
        }
        "win" => {
            let a = matrix(n, 0xc0ffee);
            let b = matrix(n, 0xc0ffef);
            let t = num(2);
            let c = measured(
                || gf2_core::field::winograd::gemm_winograd_with_threshold(&a, &b, t),
                num(3),
            );
            println!("route winograd threshold={t}");
            report("gemm", &bytes(&c), &bytes(&gemm(&a, &b)));
        }
        _ => {
            eprintln!("\nunknown mode {mode}\n{USAGE}");
            std::process::exit(2);
        }
    }
}

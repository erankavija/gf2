//! Diagnostic probe of the GF(2^4) square product gap, @/issue/fe1ad18b.
//!
//! Run through `experiments/gfpn-compare/square-gap.sh`. The code is the
//! scratch that produced the issue's indications, kept as measured.
#![allow(clippy::chunks_exact_to_as_chunks, clippy::needless_range_loop)]

use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, PreparedEnvelope, ProfileId,
    SkinnyOutputGemm, SkinnyOutputRoute,
};
use gf2_core::{
    bench_seed::{derive_seed, splitmix64, MASTER_SEED},
    field::matrix::{gemm, FieldMatrix},
    gf2m::{take_last_gf256_gemm_route, take_small_degree_gemm_route, Gf2mByte, Gf2mWideConfig},
    matrix::BitMatrix,
};
use gf2_kernels_simd::gf256_region::{detect, GemmBlock, SplitTable};
use std::{hint::black_box, time::Instant};
struct C<const D: usize, const P: u64>;
impl<const D: usize, const P: u64> Gf2mWideConfig<1> for C<D, P> {
    const M: usize = D;
    const MODULUS: [u64; 1] = [P];
    const NAME: &'static str = "probe";
}
type F = Gf2mByte<C<4, 3>>;
fn data<const D: usize, const P: u64>(n: usize, tag: &str) -> FieldMatrix<Gf2mByte<C<D, P>>> {
    let index = match n {
        64 => 6,
        256 => 7,
        1024 => 8,
        _ => 0,
    };
    let mut seed = derive_seed(MASTER_SEED, tag, 0, index, 0);
    if let Ok(v) = std::env::var(if tag == "fgemm_rect" {
        "PROBE_SEED_A"
    } else {
        "PROBE_SEED_B"
    }) {
        seed = v.parse().unwrap();
    }
    FieldMatrix::from_row_major(
        n,
        n,
        (0..n * n)
            .map(|_| Gf2mByte::new(splitmix64(&mut seed) as u8))
            .collect(),
    )
}
#[inline(never)]
fn measured<T>(mut op: impl FnMut() -> T, reps: usize, batch: usize) {
    // One warmup. The median is taken over repeated batch means (microseconds).
    black_box(op());
    let mut us = Vec::new();
    for _ in 0..reps {
        let start = Instant::now();
        for _ in 0..batch {
            black_box(op());
        }
        us.push(start.elapsed().as_secs_f64() * 1e6 / batch as f64);
    }
    let mut sorted = us.clone();
    sorted.sort_by(f64::total_cmp);
    println!("median_us={:.3} samples_us={us:.3?}", sorted[us.len() / 2]);
}
fn baseline<const D: usize, const P: u64>(n: usize, mode: &str) {
    let a = data::<D, P>(n, "fgemm_rect");
    let b = data::<D, P>(n, "fgemm_rect_b");
    if mode == "profile" {
        black_box(gemm(&a, &b));
        return;
    }
    measured(
        || gemm(&a, &b),
        7,
        match n {
            64 => 60,
            256 => 6,
            _ => 1,
        },
    );
    println!(
        "small={:?} byte={:?}",
        take_small_degree_gemm_route(),
        take_last_gf256_gemm_route()
    );
}
fn tune(mode: &str, n: usize) {
    let mut selector = CoreSelectors::CONSERVATIVE;
    let mut opt = SkinnyOutputGemm::default();
    match mode {
        "tile" => {
            opt.route = SkinnyOutputRoute::ForceSkinny;
            opt.max_cols = std::env::args().nth(4).unwrap().parse().ok();
            opt.slab_bytes = std::env::args().nth(5).unwrap().parse().ok();
        }
        "forced" | "win" => opt.route = SkinnyOutputRoute::ForceSkinny,
        "admit" => opt.max_cols = n.try_into().ok(),
        _ => return,
    }
    selector.gemm = selector.gemm.with_skinny_output(opt);
    let id = ProfileId::parse("diagnosis").unwrap();
    tuning::install(
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selector))
            .unwrap()
            .build()
            .unwrap(),
    )
    .unwrap();
}
fn mul4(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b > 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        b >>= 1;
        a <<= 1;
        if a & 16 != 0 {
            a ^= 19;
        }
    }
    r
}
// Karatsuba on a pair of pairs. Evaluation masks index the four byte planes.
const MASK: [usize; 9] = [1, 2, 3, 4, 8, 12, 5, 10, 15];
fn split(a: &FieldMatrix<F>) -> [BitMatrix; 4] {
    let n = a.rows();
    let mut out = std::array::from_fn(|_| BitMatrix::zeros(n, n));
    for r in 0..n {
        for (j, chunk) in F::as_byte_slice(a.row(r)).chunks_exact(64).enumerate() {
            let mut words = [0u64; 4];
            for (byte, octet) in chunk.chunks_exact(8).enumerate() {
                let v = u64::from_le_bytes(octet.try_into().unwrap());
                for (p, w) in words.iter_mut().enumerate() {
                    let bits =
                        ((v >> p) & 0x0101010101010101).wrapping_mul(0x0102040810204080) >> 56;
                    *w |= bits << (8 * byte);
                }
            }
            for (plane, w) in out.iter_mut().zip(words) {
                plane.row_words_mut(r)[j] = w;
            }
        }
    }
    out
}
fn evaluate(p: &[BitMatrix; 4], mask: usize) -> std::borrow::Cow<'_, BitMatrix> {
    use std::borrow::Cow;
    let first = mask.trailing_zeros() as usize;
    if mask.is_power_of_two() {
        return Cow::Borrowed(&p[first]);
    }
    let mut v = p[first].clone();
    for (i, m) in p.iter().enumerate().skip(first + 1) {
        if mask & (1 << i) != 0 {
            for r in 0..v.rows() {
                for (x, y) in v.row_words_mut(r).iter_mut().zip(m.row_words(r)) {
                    *x ^= *y;
                }
            }
        }
    }
    Cow::Owned(v)
}
fn sliced(a: &[BitMatrix; 4], b: &[BitMatrix; 4]) -> [BitMatrix; 4] {
    let n = a[0].rows();
    let mut out = std::array::from_fn(|_| BitMatrix::zeros(n, n));
    for (i, mask) in MASK.into_iter().enumerate() {
        let term =
            gf2_core::alg::m4rm::multiply(evaluate(a, mask).as_ref(), evaluate(b, mask).as_ref());
        // Outer weights 1+x², x²+x⁴, x² modulo x⁴+x+1, inner 1+x, x+x², x.
        let coeff = mul4([5, 7, 4][i / 3], [3, 6, 2][i % 3]);
        for (bit, dst) in out.iter_mut().enumerate() {
            if coeff & (1 << bit) != 0 {
                for r in 0..n {
                    for (x, y) in dst.row_words_mut(r).iter_mut().zip(term.row_words(r)) {
                        *x ^= *y;
                    }
                }
            }
        }
    }
    out
}
const fn spreads() -> [u64; 256] {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut j = 0;
        while j < 8 {
            t[i] |= (((i >> j) & 1) as u64) << (8 * j);
            j += 1;
        }
        i += 1;
    }
    t
}
const SPREAD: [u64; 256] = spreads();
fn join(planes: &[BitMatrix; 4]) -> FieldMatrix<F> {
    let n = planes[0].rows();
    let mut out = FieldMatrix::zeros(n, n);
    for r in 0..n {
        for (j, chunk) in F::as_byte_slice_mut_unchecked(out.row_mut(r))
            .chunks_exact_mut(64)
            .enumerate()
        {
            let bits = planes.each_ref().map(|p| p.row_words(r)[j].to_le_bytes());
            for (k, octet) in chunk.chunks_exact_mut(8).enumerate() {
                let v = SPREAD[bits[0][k] as usize]
                    | (SPREAD[bits[1][k] as usize] << 1)
                    | (SPREAD[bits[2][k] as usize] << 2)
                    | (SPREAD[bits[3][k] as usize] << 3);
                octet.copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    out
}
fn planes(n: usize, mode: &str) {
    let a = data::<4, 3>(n, "fgemm_rect");
    let b = data::<4, 3>(n, "fgemm_rect_b");
    let pa = split(&a);
    let pb = split(&b);
    let ans = gemm(&a, &b);
    assert_eq!(join(&sliced(&pa, &pb)), ans);
    let batch = if n == 256 { 4 } else { 1 };
    match mode {
        "sliced" => measured(|| join(&sliced(&split(&a), &split(&b))), 9, batch),
        "native" => measured(|| sliced(&pa, &pb), 9, batch),
        "binary" => measured(|| gf2_core::alg::m4rm::multiply(&pa[0], &pb[0]), 9, batch),
        _ => unreachable!(),
    }
}
fn blocked(n: usize, depth: usize, width: usize) {
    let a = data::<4, 3>(n, "fgemm_rect");
    let b = data::<4, 3>(n, "fgemm_rect_b");
    let want = gemm(&a, &b);
    let a = a.into_row_major();
    let a = F::as_byte_slice(a.as_slice());
    let b = b.into_row_major();
    let b = F::as_byte_slice(b.as_slice());
    let f = detect().unwrap();
    let t: [SplitTable; 256] = std::array::from_fn(|i| SplitTable {
        low: std::array::from_fn(|x| mul4(i as u8 & 15, x as u8)),
        high: [0; 16],
    });
    let run = || {
        let mut buf = Vec::new();
        let b = if b.as_ptr().align_offset(f.gemm_strip) != 0 {
            buf.resize(b.len() + f.gemm_strip - 1, 0);
            let off = buf.as_ptr().align_offset(f.gemm_strip);
            let s = &mut buf[off..off + b.len()];
            s.copy_from_slice(b);
            &*s
        } else {
            b
        };
        let mut c = vec![0; n * n];
        for p in (0..n).step_by(depth) {
            for j in (0..n).step_by(width) {
                (f.gemm_block_fn)(
                    &GemmBlock {
                        tables: &t,
                        a: &a[p..],
                        a_stride: n,
                        b: &b[p * n + j..],
                        b_stride: n,
                        rows: n,
                        depth: depth.min(n - p),
                        width: width.min(n - j),
                    },
                    &mut c[j..],
                    n,
                );
            }
        }
        c
    };
    assert_eq!(run(), F::as_byte_slice(want.into_row_major().as_slice()));
    measured(run, 7, if n == 256 { 5 } else { 1 });
}
mod grouped;
mod packed;
mod tower;
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mode = args[0].as_str();
    let d = args[1].parse::<usize>().unwrap();
    let n = args[2].parse::<usize>().unwrap();
    print!("indication mode={mode} degree={d} order={n} ");
    tune(mode, n);
    match mode {
        "tower" => tower::run(n, &args[3]),
        "win" => {
            let a = data::<4, 3>(n, "fgemm_rect");
            let b = data::<4, 3>(n, "fgemm_rect_b");
            let op = || {
                gf2_core::field::winograd::gemm_winograd_with_threshold(
                    &a,
                    &b,
                    args[3].parse().unwrap(),
                )
            };
            assert_eq!(op(), gemm(&a, &b));
            measured(op, 7, 1);
        }
        "group" => grouped::run(n, &args[3]),
        "packed" => packed::run(n, &args[3]),
        "sliced" | "native" | "binary" => planes(n, mode),
        "block" => blocked(n, args[3].parse().unwrap(), args[4].parse().unwrap()),
        _ => match d {
            2 => baseline::<2, 3>(n, mode),
            3 => baseline::<3, 3>(n, mode),
            4 => baseline::<4, 3>(n, mode),
            5 => baseline::<5, 5>(n, mode),
            6 => baseline::<6, 3>(n, mode),
            7 => baseline::<7, 3>(n, mode),
            8 => baseline::<8, 29>(n, mode),
            _ => unreachable!(),
        },
    }
}

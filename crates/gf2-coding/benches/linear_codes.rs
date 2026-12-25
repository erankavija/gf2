//! Encoding, syndrome and decoding benchmarks for linear block codes.
//! `--d37 CALLS --dense-cell syndrome 2 RxNx1 --seed S` runs the guard cell of
//! `LinearBlockCode::syndrome` for a code with R parity checks and length N.
//! `result` in place of CALLS prints the words of one syndrome.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

#[path = "../../gf2-core/benches/common/d37.rs"]
mod d37;

use std::process::ExitCode;

use criterion::{black_box, criterion_group, BenchmarkId, Criterion, Throughput};
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::HardDecisionDecoder;
use gf2_coding::{LinearBlockCode, SyndromeTableDecoder};
use gf2_core::rng::splitmix64;
use gf2_core::{BitMatrix, BitVec};

/// Seed salt of the received word.
const WORD_SALT: u64 = 0x1111_1111_1111_1111;

fn create_message(k: usize, pattern: usize) -> BitVec {
    let mut msg = BitVec::new();
    for i in 0..k {
        msg.push_bit((i + pattern).is_multiple_of(3));
    }
    msg
}

fn bench_hamming_encode(c: &mut Criterion) {
    let mut group = c.benchmark_group("hamming_encode");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let n = code.n();
        let k = code.k();
        let msg = create_message(k, 0);

        group.throughput(Throughput::Bytes(k as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("single", format!("({},{})", n, k)),
            &code,
            |b, code| {
                b.iter(|| {
                    let codeword = code.encode(black_box(&msg)).unwrap();
                    black_box(codeword);
                });
            },
        );
    }

    group.finish();
}

fn bench_hamming_encode_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("hamming_encode_batch");

    for (r, batch_size) in [(3, 10_000), (4, 10_000), (5, 1_000)] {
        let code = LinearBlockCode::hamming(r);
        let n = code.n();
        let k = code.k();

        let messages: Vec<BitVec> = (0..batch_size).map(|i| create_message(k, i)).collect();

        group.throughput(Throughput::Bytes((k * batch_size) as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("batch", format!("({},{})_x{}", n, k, batch_size)),
            &code,
            |b, code| {
                b.iter(|| {
                    for msg in &messages {
                        let codeword = code.encode(black_box(msg)).unwrap();
                        black_box(codeword);
                    }
                });
            },
        );
    }

    group.finish();
}

fn bench_syndrome_computation(c: &mut Criterion) {
    let mut group = c.benchmark_group("syndrome_computation");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let n = code.n();
        let k = code.k();
        let msg = create_message(k, 0);
        let codeword = code.encode(&msg).unwrap();

        group.throughput(Throughput::Bytes(n as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("syndrome", format!("({},{})", n, k)),
            &code,
            |b, code| {
                b.iter(|| {
                    let syndrome = code.syndrome(black_box(&codeword));
                    black_box(syndrome);
                });
            },
        );
    }

    group.finish();
}

fn bench_decoder_construction(c: &mut Criterion) {
    let mut group = c.benchmark_group("decoder_construction");

    for r in [3, 4, 5, 6, 7] {
        let code = LinearBlockCode::hamming(r);
        let n = code.n();
        let k = code.k();

        group.bench_with_input(
            BenchmarkId::new("syndrome_table", format!("({},{})", n, k)),
            &code,
            |b, code| {
                b.iter(|| {
                    let decoder = SyndromeTableDecoder::new(black_box(code.clone())).unwrap();
                    black_box(decoder);
                });
            },
        );
    }

    group.finish();
}

fn bench_decode_no_error(c: &mut Criterion) {
    let mut group = c.benchmark_group("decode_no_error");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let decoder = SyndromeTableDecoder::new(code.clone()).unwrap();
        let n = code.n();
        let k = code.k();

        let msg = create_message(k, 0);
        let codeword = code.encode(&msg).unwrap();

        group.throughput(Throughput::Bytes(n as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("decode", format!("({},{})", n, k)),
            &decoder,
            |b, decoder| {
                b.iter(|| {
                    let decoded = decoder.decode(black_box(&codeword));
                    black_box(decoded);
                });
            },
        );
    }

    group.finish();
}

fn bench_decode_with_error(c: &mut Criterion) {
    let mut group = c.benchmark_group("decode_with_error");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let decoder = SyndromeTableDecoder::new(code.clone()).unwrap();
        let n = code.n();
        let k = code.k();

        let msg = create_message(k, 0);
        let mut corrupted = code.encode(&msg).unwrap();

        let error_pos = n / 2;
        corrupted.set(error_pos, !corrupted.get(error_pos));

        group.throughput(Throughput::Bytes(n as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("decode_corrected", format!("({},{})", n, k)),
            &decoder,
            |b, decoder| {
                b.iter(|| {
                    let decoded = decoder.decode(black_box(&corrupted));
                    black_box(decoded);
                });
            },
        );
    }

    group.finish();
}

fn bench_decode_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("decode_batch");

    for (r, batch_size) in [(3, 10_000), (4, 10_000), (5, 1_000)] {
        let code = LinearBlockCode::hamming(r);
        let decoder = SyndromeTableDecoder::new(code.clone()).unwrap();
        let n = code.n();
        let k = code.k();

        let codewords: Vec<BitVec> = (0..batch_size)
            .map(|i| {
                let msg = create_message(k, i);
                let mut codeword = code.encode(&msg).unwrap();

                if i % 2 == 0 {
                    let error_pos = (i * 7) % n;
                    codeword.set(error_pos, !codeword.get(error_pos));
                }

                codeword
            })
            .collect();

        group.throughput(Throughput::Bytes((n * batch_size) as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("batch", format!("({},{})_x{}", n, k, batch_size)),
            &decoder,
            |b, decoder| {
                b.iter(|| {
                    for codeword in &codewords {
                        let decoded = decoder.decode(black_box(codeword));
                        black_box(decoded);
                    }
                });
            },
        );
    }

    group.finish();
}

fn bench_encode_decode_roundtrip(c: &mut Criterion) {
    let mut group = c.benchmark_group("encode_decode_roundtrip");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let decoder = SyndromeTableDecoder::new(code.clone()).unwrap();
        let n = code.n();
        let k = code.k();

        let msg = create_message(k, 42);

        group.throughput(Throughput::Bytes(k as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("roundtrip", format!("({},{})", n, k)),
            &(&code, &decoder),
            |b, (code, decoder)| {
                b.iter(|| {
                    let codeword = code.encode(black_box(&msg)).unwrap();
                    let decoded = decoder.decode(black_box(&codeword));
                    black_box(decoded);
                });
            },
        );
    }

    group.finish();
}

fn bench_project_message(c: &mut Criterion) {
    let mut group = c.benchmark_group("project_message");

    for r in [3, 4, 5, 6] {
        let code = LinearBlockCode::hamming(r);
        let n = code.n();
        let k = code.k();

        let msg = create_message(k, 0);
        let codeword = code.encode(&msg).unwrap();

        group.throughput(Throughput::Bytes(k as u64 / 8));
        group.bench_with_input(
            BenchmarkId::new("project", format!("({},{})", n, k)),
            &code,
            |b, code| {
                b.iter(|| {
                    let extracted = code.project_message(black_box(&codeword));
                    black_box(extracted);
                });
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_hamming_encode,
    bench_hamming_encode_batch,
    bench_syndrome_computation,
    bench_decoder_construction,
    bench_decode_no_error,
    bench_decode_with_error,
    bench_decode_batch,
    bench_encode_decode_roundtrip,
    bench_project_message,
);

/// A systematic code with uniform parity bits, so that H is dense.
fn uniform_systematic_code(checks: usize, n: usize, mut seed: u64) -> LinearBlockCode {
    let k = n - checks;
    let mut g = BitMatrix::zeros(k, n);
    let mut h = BitMatrix::zeros(checks, n);
    for row in 0..k {
        g.set(row, row, true);
        for check in 0..checks {
            let bit = splitmix64(&mut seed) & 1 != 0;
            g.set(row, k + check, bit);
            h.set(check, row, bit);
        }
    }
    for check in 0..checks {
        h.set(check, k + check, true);
    }
    LinearBlockCode::new_systematic(g, Some(h))
}

/// `None` stands for invalid arguments.
fn guard(args: &[String]) -> Option<ExitCode> {
    let [calls, mode, token, field, shape, flag, seed] = args else {
        return None;
    };
    if [mode, token, field, flag] != ["--dense-cell", "syndrome", "2", "--seed"] {
        return None;
    }
    let request = d37::Request::parse(calls)?;
    let shape: Vec<usize> = shape
        .split('x')
        .map(|side| side.parse().ok())
        .collect::<Option<_>>()?;
    let &[checks, n @ 1..=4096, 1] = shape.as_slice() else {
        return None;
    };
    if !(1..n).contains(&checks) {
        return None;
    }
    let seed: u64 = seed.parse().ok()?;
    let setup = || {
        let mut state = seed ^ WORD_SALT;
        let mut word = BitVec::with_capacity(n);
        for _ in 0..n {
            word.push_bit(splitmix64(&mut state) & 1 != 0);
        }
        (uniform_systematic_code(checks, n, seed), word)
    };
    if matches!(request, d37::Request::Result) {
        let (code, word) = setup();
        let syndrome = code.syndrome(&word)?;
        let words: Vec<_> = syndrome.words().iter().map(u64::to_string).collect();
        println!("{}", words.join(" "));
        return Some(ExitCode::SUCCESS);
    }
    let inputs = serde_json::json!({
        "selector": token, "carrier": "LinearBlockCode", "shape": shape,
        "seed_a": seed, "seed_b": seed ^ WORD_SALT,
    });
    Some(request.run(inputs, setup, |(code, word)| {
        d37::timed(|| code.syndrome(black_box(word)))
    }))
}

fn run(args: Vec<String>) -> ExitCode {
    if let Some((flag, rest)) = args.split_first() {
        if flag == "--d37" {
            return guard(rest).unwrap_or(ExitCode::from(2));
        }
    }
    benches();
    Criterion::default().configure_from_args().final_summary();
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    d37::run_witness(run)
}

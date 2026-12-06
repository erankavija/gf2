//! Encoding and decoding benchmarks for DVB-T2 LDPC codes.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use gf2_coding::ldpc::encoding::EncodingCache;
use gf2_coding::ldpc::{DecodedWord, LdpcBatchDecoder, LdpcCode, LdpcDecoder, LdpcEncoder};
use gf2_coding::llr::Llr;
use gf2_coding::pooled::PooledBatchDecoder;
use gf2_coding::traits::block::BatchEncoder;
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::{BatchSoftDecoder, DecodeOutcome, IterativeSoftDecoder};
use gf2_coding::{CodeRate, DecoderConfig};
use gf2_core::BitVec;
use std::path::PathBuf;

fn load_cache() -> Option<EncodingCache> {
    let cache_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/ldpc/dvb_t2");
    if cache_dir.exists() {
        EncodingCache::from_directory(&cache_dir).ok()
    } else {
        None
    }
}

fn bench_ldpc_encode_single(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let cache = load_cache();
    let encoder = match cache.as_ref() {
        Some(c) => LdpcEncoder::with_cache(code.clone(), c),
        None => LdpcEncoder::new(code.clone()),
    };

    let message = BitVec::zeros(gf2_coding::traits::block::BlockCode::k(&encoder));

    let mut group = c.benchmark_group("ldpc_encode_single");
    group.throughput(Throughput::Bytes(
        gf2_coding::traits::block::BlockCode::k(&encoder) as u64 / 8,
    ));

    group.bench_function("dvb_t2_normal_rate_3_5", |b| {
        b.iter(|| black_box(encoder.encode(black_box(&message)).unwrap()));
    });

    group.finish();
}

fn bench_ldpc_encode_batch(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let cache = load_cache();
    let encoder = match cache.as_ref() {
        Some(c) => LdpcEncoder::with_cache(code.clone(), c),
        None => LdpcEncoder::new(code.clone()),
    };

    let message = BitVec::zeros(code.k());
    let mut workspace = encoder.encode_workspace().expect("a prepared encoder");

    let mut group = c.benchmark_group("ldpc_encode_batch");

    for batch_size in [10, 50, 100, 202].iter() {
        let messages: Vec<_> = (0..*batch_size).map(|_| message.clone()).collect();
        let mut codewords = vec![BitVec::zeros(code.n()); *batch_size];

        group.throughput(Throughput::Bytes((code.k() * batch_size) as u64 / 8));
        group.bench_with_input(
            BenchmarkId::from_parameter(batch_size),
            batch_size,
            |b, _| {
                b.iter(|| {
                    encoder
                        .encode_batch_into(black_box(&messages), &mut workspace, &mut codewords)
                        .expect("k-bit messages");
                    black_box(&codewords);
                });
            },
        );
    }

    group.finish();
}

fn bench_ldpc_decode_single(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let mut decoder = LdpcDecoder::new(code.clone());

    let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(10.0f32)).collect();

    let mut group = c.benchmark_group("ldpc_decode_single");
    group.throughput(Throughput::Bytes(code.k() as u64 / 8));

    group.bench_function("dvb_t2_normal_rate_3_5", |b| {
        b.iter(|| {
            decoder.reset();
            black_box(decoder.decode_iterative(black_box(&llrs), 50))
        });
    });

    group.finish();
}

fn bench_ldpc_decode_batch(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);

    let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(10.0f32)).collect();

    let mut decoder = PooledBatchDecoder::new(|| {
        LdpcBatchDecoder::new(
            code.clone(),
            DecoderConfig::default(),
            50,
            DecodedWord::Message,
        )
    });

    let mut group = c.benchmark_group("ldpc_decode_batch");

    for batch_size in [10, 50, 100, 202].iter() {
        let llr_blocks: Vec<Vec<Llr>> = (0..*batch_size).map(|_| llrs.clone()).collect();

        let frames: Vec<&[Llr]> = llr_blocks.iter().map(Vec::as_slice).collect();
        let mut decoded = vec![BitVec::new(); *batch_size];
        let mut outcomes = vec![DecodeOutcome::default(); *batch_size];

        group.throughput(Throughput::Bytes((code.k() * batch_size) as u64 / 8));
        group.bench_with_input(
            BenchmarkId::from_parameter(batch_size),
            batch_size,
            |b, _| {
                b.iter(|| {
                    decoder.decode_batch(black_box(&frames), &mut decoded, &mut outcomes);
                    black_box((&decoded, &outcomes));
                });
            },
        );
    }

    group.finish();
}

fn bench_cache_load(c: &mut Criterion) {
    let cache_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/ldpc/dvb_t2");

    if !cache_dir.exists() {
        eprintln!(
            "Cache not found at {:?}, skipping cache benchmark",
            cache_dir
        );
        return;
    }

    let mut group = c.benchmark_group("cache_operations");

    group.bench_function("load_all_12_configs", |b| {
        b.iter(|| black_box(EncodingCache::from_directory(black_box(&cache_dir)).unwrap()));
    });

    group.finish();
}

fn bench_encoder_creation(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let cache = load_cache();

    let mut group = c.benchmark_group("encoder_creation");

    if let Some(ref cache) = cache {
        group.bench_function("with_cache", |b| {
            b.iter(|| {
                black_box(LdpcEncoder::with_cache(
                    black_box(code.clone()),
                    black_box(cache),
                ))
            });
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_ldpc_encode_single,
    bench_ldpc_encode_batch,
    bench_ldpc_decode_single,
    bench_ldpc_decode_batch,
    bench_cache_load,
    bench_encoder_creation,
);

criterion_main!(benches);

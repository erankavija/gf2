//! Thread-scaling benchmarks on small LDPC batches; they need the `parallel`
//! feature and read `RAYON_NUM_THREADS`.

use criterion::{criterion_group, criterion_main, Criterion};

#[cfg(feature = "parallel")]
use criterion::{black_box, BenchmarkId, Throughput};
#[cfg(feature = "parallel")]
use gf2_coding::ldpc::encoding::EncodingCache;
#[cfg(feature = "parallel")]
use gf2_coding::ldpc::{DecodedWord, LdpcBatchDecoder, LdpcCode, LdpcEncoder};
#[cfg(feature = "parallel")]
use gf2_coding::llr::Llr;
#[cfg(feature = "parallel")]
use gf2_coding::pooled::PooledBatchDecoder;
#[cfg(feature = "parallel")]
use gf2_coding::traits::block::BatchEncoder;
#[cfg(feature = "parallel")]
use gf2_coding::traits::{BatchSoftDecoder, DecodeOutcome};
#[cfg(feature = "parallel")]
use gf2_coding::CodeRate;
#[cfg(feature = "parallel")]
use gf2_coding::DecoderConfig;
#[cfg(feature = "parallel")]
use gf2_core::BitVec;
#[cfg(feature = "parallel")]
use std::path::PathBuf;

#[cfg(feature = "parallel")]
fn load_cache() -> Option<EncodingCache> {
    let cache_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/ldpc/dvb_t2");
    if cache_dir.exists() {
        EncodingCache::from_directory(&cache_dir).ok()
    } else {
        None
    }
}

#[cfg(feature = "parallel")]
fn bench_ldpc_encode_quick(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let cache = load_cache();
    let encoder = match cache.as_ref() {
        Some(c) => LdpcEncoder::with_cache(code.clone(), c),
        None => LdpcEncoder::new(code.clone()),
    };

    let message = BitVec::zeros(code.k());
    let batch_size = 10;
    let messages: Vec<_> = (0..batch_size).map(|_| message.clone()).collect();
    let mut workspace = encoder.encode_workspace().expect("a prepared encoder");
    let mut codewords = vec![BitVec::zeros(code.n()); batch_size];

    let mut group = c.benchmark_group("ldpc_encode_quick");
    group.throughput(Throughput::Bytes((code.k() * batch_size) as u64 / 8));

    group.bench_function("encode_batch_10", |b| {
        b.iter(|| {
            encoder
                .encode_batch_into(black_box(&messages), &mut workspace, &mut codewords)
                .expect("k-bit messages");
            black_box(&codewords);
        });
    });

    group.finish();
}

/// Pool of LDPC batch decoders returning message bits, built once outside the
/// timed closures.
#[cfg(feature = "parallel")]
fn message_pool(code: &LdpcCode, max_iterations: usize) -> PooledBatchDecoder<LdpcBatchDecoder> {
    PooledBatchDecoder::new(|| {
        LdpcBatchDecoder::new(
            code.clone(),
            DecoderConfig::default(),
            max_iterations,
            DecodedWord::Message,
        )
    })
}

#[cfg(feature = "parallel")]
fn bench_ldpc_decode_quick(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(10.0f32)).collect();
    let batch_size = 10;
    let llr_blocks: Vec<Vec<Llr>> = (0..batch_size).map(|_| llrs.clone()).collect();

    let frames: Vec<&[Llr]> = llr_blocks.iter().map(Vec::as_slice).collect();
    let mut decoder = message_pool(&code, 20);
    let mut decoded = vec![BitVec::new(); batch_size];
    let mut outcomes = vec![DecodeOutcome::default(); batch_size];

    let mut group = c.benchmark_group("ldpc_decode_quick");
    group.throughput(Throughput::Bytes((code.k() * batch_size) as u64 / 8));

    group.bench_function("decode_batch_10", |b| {
        b.iter(|| {
            decoder.decode_batch(black_box(&frames), &mut decoded, &mut outcomes);
            black_box((&decoded, &outcomes));
        });
    });

    group.finish();
}

#[cfg(feature = "parallel")]
fn bench_batch_sizes(c: &mut Criterion) {
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(10.0f32)).collect();

    let mut decoder = message_pool(&code, 20);

    let mut group = c.benchmark_group("batch_size_scaling");

    for batch_size in [1, 5, 10, 20].iter() {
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

#[cfg(feature = "parallel")]
fn print_config(c: &mut Criterion) {
    use std::env;

    let num_threads = env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or_else(num_cpus::get);

    c.bench_function("_print_config", |b| {
        eprintln!("\n=== Benchmark Configuration ===");
        eprintln!("RAYON_NUM_THREADS: {}", num_threads);
        eprintln!("Physical cores: {}", num_cpus::get_physical());
        eprintln!("Logical cores: {}", num_cpus::get());
        eprintln!("Batch sizes: 1, 5, 10, 20");
        eprintln!("LDPC iterations: 20 (reduced for speed)");
        eprintln!("================================\n");

        b.iter(|| {});
    });
}

#[cfg(feature = "parallel")]
criterion_group!(
    benches,
    print_config,
    bench_ldpc_encode_quick,
    bench_ldpc_decode_quick,
    bench_batch_sizes,
);

#[cfg(not(feature = "parallel"))]
fn no_parallel_warning(_: &mut Criterion) {
    eprintln!("This benchmark requires the 'parallel' feature.");
    eprintln!("Run with: cargo bench --bench quick_parallel --features parallel");
}

#[cfg(not(feature = "parallel"))]
criterion_group!(benches, no_parallel_warning);

criterion_main!(benches);
